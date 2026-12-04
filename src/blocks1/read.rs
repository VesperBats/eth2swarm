//! Reading blocks1 back and verifying it (`docs/blocks1.md`, "Reading a header"): a header
//! from its period record and `historical_summaries`, or by walking parent hashes from a
//! finalized header the light client verified; then its body and receipts against it.
//!
//! The reader never probes: it reads a period or group record only once a record put after
//! it is known to exist (a header record of a later period or group, or the end record). One
//! read rests on less: the origin, read with the trusted block's header record. The origin is
//! put right after the first header record, so while the trusted block is the dataset's first
//! block, the origin may be missing for the time of one `put_record`; that read fails, and the
//! caller tries again.
//!
//! Every header a walk verifies against a [`Trusted`] is kept in it (number, hash and parent
//! hash), the whole group file once its last header is tied to the chain, and a later walk
//! against it starts from the nearest one above its block instead of from the trusted block:
//! verifying the newest blocks one by one walks each block once per `Trusted` (a new one, for
//! a newer finalized block, walks again). A kept header was checked along the chain to the
//! trusted block; one is never taken from another `Trusted`. Blocks proven by their period
//! record are not kept: no walk can start from them, since a walk of a kind 3 block stays
//! above the periods whose records are known (older eras, kinds 1 and 2, are not published
//! yet; when they are, their walk will want those as starts).

use std::collections::BTreeMap;
use std::sync::Mutex;

use alloy::consensus::{Header, ReceiptEnvelope};
use alloy::primitives::{Address, B256, keccak256};
use alloy::rlp::Decodable;
use anyhow::{Context, Result, ensure};

use super::beacon::{BeaconEras, ENTRY_SIZE, Entry, SLOTS_PER_PERIOD};
use super::layout::{
    Anchor, EndRecord, GROUP_BLOCKS, GroupRecord, HeaderRecord, OriginRecord, PeriodRecord, end_id,
    group_id, header_id, origin_id, period_id,
};
use super::receipts;
use crate::chain::{Body, check_body};
use crate::swarm::bmt::CHUNK_SIZE;
use crate::swarm::file::{ChunkSource, read_leaf, read_leaves};
use crate::swarm::soc::{self, soc_address};

/// The largest body, receipts or group file read whole.
const MAX_FILE: u64 = 64 << 20;

/// What the light client (`lc1`) has verified, which every check ends at, with what the
/// reader learned of the dataset from it. Made by [`Reader::trusted`], which reads the
/// trusted block's header record and the origin once for every block verified against it.
pub struct Trusted<'a> {
    /// A verified block blocks1 holds, by number and hash: a finalized block the light client
    /// verified (`F_k` of `docs/blocks1.md`, *No head record*), or the last block of an ended
    /// dataset ([`Reader::ended`]).
    finalized: (u64, B256),
    /// The parent hash its header names: where a walk from it goes on.
    finalized_parent: B256,
    /// `block_summary_root` of every `historical_summaries` entry, from Capella's period on.
    block_summary_roots: &'a [B256],
    /// Every period up to this one has its record out (`None`: none known yet).
    periods_known: Option<u64>,
    /// The dataset's first block.
    first_block: u64,
    /// Headers verified against this one: number → (hash, parent hash).
    verified: Mutex<BTreeMap<u64, (B256, B256)>>,
    /// The dataset it was read from: a `Trusted` serves only the reader that made it.
    owner: Address,
    chain_id: u64,
}

/// The most headers a [`Trusted`] keeps (a week of blocks is about 50,400); past it, the lowest
/// go first, so a walk that goes below them keeps its upper headers until the bound and loses
/// its lowest, and a later walk down there starts again from the lowest one still kept.
const VERIFIED_MAX: usize = 1 << 16;

impl Trusted<'_> {
    /// Keeps a header verified against this one.
    fn keep(&self, n: u64, hash: B256, parent: B256) {
        let mut v = self.verified.lock().expect("not poisoned");
        v.insert(n, (hash, parent));
        while v.len() > VERIFIED_MAX {
            v.pop_first();
        }
    }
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
    eras: BeaconEras,
}

impl<S: ChunkSource> Reader<S> {
    pub fn new(src: S, owner: Address, chain_id: u64) -> Result<Self> {
        Ok(Self {
            src,
            owner,
            chain_id,
            eras: BeaconEras::for_chain(chain_id)?,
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
            n,
        )?;
        let anchor = self.eras.anchor_for(n, rec.header.timestamp)?;
        ensure!(
            rec.anchor == anchor,
            "header record {n} names anchor {:?}, its era's is {anchor:?}",
            rec.anchor
        );
        let hash = rec.hash();
        let header = rec.header.clone();
        Ok((rec, header, hash))
    }

    fn period_of(&self, header: &Header) -> Result<u64> {
        Ok(self.eras.slot_of(header.timestamp)? / SLOTS_PER_PERIOD)
    }

    /// What every check against `finalized` ends at: a block the light client verified that
    /// the dataset holds, or `ended` the last block [`Reader::ended`] verified. Reads its header
    /// record, checked against the hash, and the origin, once.
    pub async fn trusted<'a>(
        &self,
        finalized: (u64, B256),
        ended: bool,
        block_summary_roots: &'a [B256],
    ) -> Result<Trusted<'a>> {
        let (_, header, hash) = self.record(finalized.0).await.with_context(|| {
            format!(
                "block {}, which checks end at, is not in blocks1 (yet)",
                finalized.0
            )
        })?;
        ensure!(
            hash == finalized.1,
            "header record {} hashes to {hash}, the trusted hash is {}",
            finalized.0,
            finalized.1
        );
        // A period's record is put before the header record of the next period's first block,
        // and before the end record: every period before the trusted block's has its record,
        // and the trusted block's own once the dataset has ended.
        let at = self.period_of(&header)?;
        let periods_known = if ended { Some(at) } else { at.checked_sub(1) };
        let trusted = Trusted {
            finalized,
            finalized_parent: header.parent_hash,
            block_summary_roots,
            periods_known,
            first_block: self.origin().await?.first_block,
            verified: Mutex::default(),
            owner: self.owner,
            chain_id: self.chain_id,
        };
        trusted.keep(finalized.0, hash, header.parent_hash);
        Ok(trusted)
    }

    /// An ended dataset's last block, verified through its last period's record, which the
    /// end record is put after (`docs/blocks1.md`, "An ended dataset"): the block to read the
    /// dataset from ([`Reader::trusted`] with `ended`) once no finality record names a block
    /// it holds. The reader asks only once it has reason to think the dataset has ended: on a
    /// dataset that has not, the read is a miss, which is a timeout on a real node, and an
    /// error here like any other failure to read the record.
    pub async fn ended(&self, block_summary_roots: &[B256]) -> Result<(u64, B256)> {
        let raw = self
            .soc(end_id(self.chain_id))
            .await
            .context("reading the end record")?;
        let end = EndRecord::decode(&raw)?;
        let (_, header, hash) = self.record(end.last_block).await?;
        let period = self.period_of(&header)?;
        ensure!(
            period == end.last_period,
            "the end record names period {} for block {}, which is in period {period}",
            end.last_period,
            end.last_block
        );
        let root = period
            .checked_sub(self.eras.capella_period)
            .and_then(|i| block_summary_roots.get(i as usize))
            .with_context(|| {
                format!(
                    "the dataset ended in period {period}, which the light client does not \
                     list as closed yet: try again later"
                )
            })?;
        let slot = self.eras.slot_of(header.timestamp)?;
        let (rec, leaf) = self.period_entry(period, slot).await?;
        self.check_entry(&rec, &leaf, end.last_block, &hash, slot, root)?;
        end.check(&rec, hash)?;
        Ok((end.last_block, hash))
    }

    /// Block `n`'s header, verified: by its period record if its period is closed and the
    /// record exists, else by walking parent hashes from the finalized block.
    pub async fn verify(&self, n: u64, trusted: &Trusted<'_>) -> Result<Verified> {
        let (finalized, _) = trusted.finalized;
        ensure!(
            (trusted.owner, trusted.chain_id) == (self.owner, self.chain_id),
            "a Trusted made by the reader of owner {} on chain {}",
            trusted.owner,
            trusted.chain_id
        );
        ensure!(
            n <= finalized,
            "block {n} is after the finalized block {finalized}"
        );
        ensure!(
            n >= trusted.first_block,
            "block {n} is before the dataset's first block {}",
            trusted.first_block
        );
        let (record, header, hash) = self.record(n).await?;
        if record.anchor == Anchor::HistoricalSummaries {
            let slot = self.eras.slot_of(header.timestamp)?;
            let period = slot / SLOTS_PER_PERIOD;
            if trusted.periods_known.is_some_and(|k| period <= k) {
                // Its record is known to exist: a record or proof that is missing, or does
                // not hold, is a failure, not a reason to walk; and the walk would cross
                // periods whose records are out, which it never does.
                let index = period - self.eras.capella_period;
                let root = trusted
                    .block_summary_roots
                    .get(index as usize)
                    .with_context(|| {
                        format!(
                            "block {n}'s period {period} is not closed for the light client \
                             yet, though its record is out: try again with newer \
                             historical_summaries"
                        )
                    })?;
                let (rec, leaf) = self.period_entry(period, slot).await?;
                self.check_entry(&rec, &leaf, n, &hash, slot, root)?;
                return Ok(Verified {
                    hash,
                    header,
                    record,
                    by: By::Period,
                });
            }
        }
        self.walk(trusted, n, hash).await?;
        trusted.keep(n, hash, header.parent_hash);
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
            .eras
            .fork_at(slot)
            .with_context(|| format!("slot {slot} before Bellatrix"))?;
        let entry = Entry::decode(&leaf[at..at + ENTRY_SIZE], rec.anchor, fork)?
            .with_context(|| format!("period {} has no entry for slot {slot}", rec.period))?;
        entry
            .verify_summaries(hash, slot, fork, block_summary_root)
            .with_context(|| format!("block {n}"))
    }

    /// Checks that block `n` (between the dataset's first block and the trusted one) is
    /// `want`, walking parent hashes back from the nearest verified header above it (the
    /// trusted block at the latest), through group files where the group is complete and
    /// header records elsewhere. Every header passed is kept as verified.
    async fn walk(&self, trusted: &Trusted<'_>, n: u64, want: B256) -> Result<()> {
        let (top, top_hash) = trusted.finalized;
        ensure!(
            (trusted.first_block..=top).contains(&n),
            "a walk from block {top} back to {n}"
        );
        let start = trusted
            .verified
            .lock()
            .expect("not poisoned")
            .range(n..=top)
            .next()
            .map(|(m, (h, p))| (*m, *h, *p));
        let (mut at, mut hash, mut parent) =
            start.unwrap_or((top, top_hash, trusted.finalized_parent));
        while at > n {
            let before = at - 1;
            let group = before / GROUP_BLOCKS;
            // A group's record is put before the header record of the next group's first
            // block, so it exists once the walk stands on a later group: no probe.
            let headers = if (group + 1) * GROUP_BLOCKS <= at {
                Some(self.group_headers(group).await?)
            } else {
                None
            };
            match headers {
                Some(hs) => {
                    // Oldest first, each one the parent of the next (`group_headers`): once the
                    // last is the parent of block `at`, every header of the file is verified,
                    // and all are kept, those below `n` too.
                    let (last, last_hash) = hs.last().context("an empty group file")?;
                    ensure!(
                        *last_hash == parent,
                        "group {group}: block {} hashes to {last_hash}, its child names {parent}",
                        last.number
                    );
                    for (h, h_hash) in &hs {
                        trusted.keep(h.number, *h_hash, h.parent_hash);
                    }
                    let (h, h_hash) = &hs[n.saturating_sub(hs[0].0.number) as usize];
                    (at, hash, parent) = (h.number, *h_hash, h.parent_hash);
                }
                // Block `n`'s own record is the caller's: compared, not read again.
                None if before == n => (at, hash) = (n, parent),
                None => {
                    let (_, header, h) = self.record(before).await?;
                    ensure!(
                        h == parent,
                        "header record {before} hashes to {h}, its child names {parent}"
                    );
                    (at, hash, parent) = (before, h, header.parent_hash);
                    trusted.keep(at, hash, parent);
                }
            }
        }
        ensure!(
            hash == want,
            "block {n}: header record hashes to {want}, the chain from the finalized block \
             says {hash}"
        );
        Ok(())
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

#[cfg(test)]
mod tests {
    use super::super::beacon::{Fork, VectorTree, branch_root};
    use super::super::publish::tests::{SLOT0, block};
    use super::super::publish::{Planned, Publisher, State};
    use super::*;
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
        /// Stores a step's files, then its records, as the follower does.
        fn put(&self, signer: &PrivateKeySigner, planned: Planned) {
            let mut m = self.0.lock().unwrap();
            for f in planned.files {
                crate::swarm::file::file_tree(&f.data, &mut |a, span, p| {
                    m.insert(a, crate::swarm::file::chunk_wire(span, p));
                    Ok(())
                })
                .unwrap();
            }
            for r in planned.records {
                let s = soc::sign(signer, r.identifier, r.payload).unwrap();
                m.insert(soc_address(&r.identifier, &signer.address()), s.wire());
            }
        }
        fn remove_soc(&self, owner: Address, id: B256) {
            self.0.lock().unwrap().remove(&soc_address(&id, &owner));
        }
    }

    const FIRST: u64 = 24_000_030;

    /// 200 blocks from `FIRST`, one per slot from `SLOT0`, published into a store; returns
    /// it, the owner, every block's hash and the publisher.
    fn chain() -> (Store, PrivateKeySigner, Vec<B256>, Publisher) {
        let signer = PrivateKeySigner::from_bytes(&B256::repeat_byte(5)).unwrap();
        let store = Store::default();
        let mut p = Publisher::new(1, State::default()).unwrap();
        let mut parent = B256::repeat_byte(0xaa);
        let mut hashes = Vec::new();
        for i in 0..200 {
            let (h, b) = block(FIRST + i, SLOT0 + i, parent);
            let planned = p.block(&h, &b, &[]).unwrap();
            p.commit(planned.state.clone());
            store.put(&signer, planned);
            parent = h.hash_slow();
            hashes.push(parent);
        }
        (store, signer, hashes, p)
    }

    fn reader(store: &Store, signer: &PrivateKeySigner) -> Reader<Store> {
        Reader::new(store.clone(), signer.address(), 1).unwrap()
    }

    /// The period's proofs from a made-up beacon chain: each block's beacon root from a
    /// made-up execution branch, then the period's block roots. Returns the entries and the
    /// period's `block_summary_root`.
    fn period(hashes: &[B256]) -> (Vec<Option<Entry>>, B256) {
        let fork = Fork::Fulu;
        let branch: Vec<B256> = (0..12u64).map(|i| keccak256(i.to_be_bytes())).collect();
        let mut roots: Vec<B256> = (0..SLOTS_PER_PERIOD)
            .map(|i| keccak256((i + 7).to_be_bytes()))
            .collect();
        for (i, h) in hashes.iter().enumerate() {
            roots[i] = branch_root(h, &branch, fork.execution_gindex()).unwrap();
        }
        let tree = VectorTree::new(&roots);
        let mut entries = vec![None; SLOTS_PER_PERIOD as usize];
        for i in 0..hashes.len() {
            entries[i] = Some(Entry {
                beacon_block_root: roots[i],
                roots_branch: tree.branch(i),
                execution_branch: branch.clone(),
            });
        }
        (entries, tree.root())
    }

    /// `historical_summaries` roots up to period 1,700, its root last.
    fn summaries(root: B256) -> Vec<B256> {
        let mut s = vec![B256::ZERO; (1_700 - 758) as usize];
        s.push(root);
        s
    }

    /// Closes period 1,700 with its record and publishes the next period's first block.
    fn close(
        store: &Store,
        signer: &PrivateKeySigner,
        hashes: &mut Vec<B256>,
        p: &mut Publisher,
    ) -> B256 {
        let (entries, root) = period(hashes);
        let n = FIRST + hashes.len() as u64;
        let (h, b) = block(n, SLOT0 + SLOTS_PER_PERIOD, *hashes.last().unwrap());
        let planned = p.period(&h, 1_700, &entries).unwrap();
        p.commit(planned.state.clone());
        store.put(signer, planned);
        let planned = p.block(&h, &b, &[]).unwrap();
        p.commit(planned.state.clone());
        store.put(signer, planned);
        hashes.push(h.hash_slow());
        root
    }

    #[tokio::test]
    async fn walks_through_groups_and_records() {
        let (store, signer, hashes, _) = chain();
        let top = (FIRST + 199, hashes[199]);
        // A group record known to exist and missing is a failure, not a reason to probe on.
        let gone = Store(Arc::new(Mutex::new(store.0.lock().unwrap().clone())));
        gone.remove_soc(signer.address(), group_id(1, (FIRST + 100) / GROUP_BLOCKS));
        let r = reader(&gone, &signer);
        let trusted = r.trusted(top, false, &[]).await.unwrap();
        assert!(r.verify(FIRST + 40, &trusted).await.is_err());
        // Above the missing group: header records only.
        let v = r.verify(FIRST + 170, &trusted).await.unwrap();
        assert_eq!((v.hash, v.by), (hashes[170], By::Walk));

        let r = reader(&store, &signer);
        let trusted = r.trusted(top, false, &[]).await.unwrap();
        for n in [
            FIRST + 199,
            FIRST + 150,
            FIRST + 97,
            FIRST + 34,
            FIRST + 33,
            FIRST,
        ] {
            let v = r.verify(n, &trusted).await.unwrap();
            assert_eq!(v.hash, hashes[(n - FIRST) as usize], "block {n}");
        }
        // Every header passed is kept: with the groups gone now, the blocks walked before
        // still verify.
        for g in 0..4 {
            store.remove_soc(signer.address(), group_id(1, FIRST / GROUP_BLOCKS + g));
        }
        assert_eq!(
            r.verify(FIRST + 40, &trusted).await.unwrap().hash,
            hashes[40]
        );
        assert!(r.body(&v).await.unwrap().transactions.is_empty());
        assert!(r.receipts(&v).await.unwrap().is_empty());
        assert_eq!(r.origin().await.unwrap().first_block, FIRST);
        // Before the origin: refused before any read of a record that was never written.
        let e = r.verify(FIRST - 1, &trusted).await.unwrap_err().to_string();
        assert!(e.contains("before the dataset's first block"), "{e}");
        // A trusted hash the record does not have.
        assert!(r.trusted((top.0, B256::ZERO), false, &[]).await.is_err());
        // Another reader's Trusted is refused.
        let other = PrivateKeySigner::from_bytes(&B256::repeat_byte(6)).unwrap();
        assert!(
            reader(&store, &other)
                .verify(FIRST, &trusted)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn a_walk_uses_only_its_own_trusted_headers() {
        let (store, signer, hashes, _) = chain();
        let r = reader(&store, &signer);
        let high = r
            .trusted((FIRST + 199, hashes[199]), false, &[])
            .await
            .unwrap();
        r.verify(FIRST + 100, &high).await.unwrap();
        // Header record 120 forged after that: a lower Trusted walks it and refuses it, even
        // though the higher one holds the real chain below it.
        let (h, b) = block(FIRST + 120, SLOT0 + 120, B256::repeat_byte(1));
        let p = Publisher::new(1, State::default()).unwrap();
        // The header record only: a fresh publisher also plans an origin, which would move
        // the dataset's first block to 120 and refuse block 110 before any walk.
        let mut forged = p.block(&h, &b, &[]).unwrap();
        forged.records.truncate(1);
        store.put(&signer, forged);
        let low = r
            .trusted((FIRST + 130, hashes[130]), false, &[])
            .await
            .unwrap();
        let e = r.verify(FIRST + 110, &low).await.unwrap_err();
        assert!(format!("{e:#}").contains("its child names"), "{e:#}");
        // The higher one walks from what it kept, and never reads 120 again.
        assert_eq!(
            r.verify(FIRST + 110, &high).await.unwrap().hash,
            hashes[110]
        );
    }

    #[tokio::test]
    async fn a_forged_record_is_caught_by_the_walk() {
        let (store, signer, hashes, _) = chain();
        let (h, b) = block(FIRST + 10, SLOT0 + 10, B256::repeat_byte(1));
        let p = Publisher::new(1, State::default()).unwrap();
        let mut forged = p.block(&h, &b, &[]).unwrap();
        forged.records.truncate(1);
        store.put(&signer, forged);
        // The owner signed a header record for block 10 that is not the chain's: the record
        // checks out on its own, and only the walk from the finalized block refuses it.
        let r = reader(&store, &signer);
        let trusted = r
            .trusted((FIRST + 199, hashes[199]), false, &[])
            .await
            .unwrap();
        let e = r.verify(FIRST + 10, &trusted).await.unwrap_err();
        assert!(
            format!("{e:#}").contains("the chain from the finalized block"),
            "{e:#}"
        );
    }

    #[tokio::test]
    async fn a_closed_period_proves_without_a_walk_once_its_record_is_known() {
        let (store, signer, mut hashes, mut p) = chain();
        let r = reader(&store, &signer);
        let (_, root) = period(&hashes);
        let summaries = summaries(root);
        // The light client lists period 1,700 as closed, but the trusted block is in it: the
        // record is not known to exist, so the block is walked, with no probe.
        let trusted = r
            .trusted((FIRST + 199, hashes[199]), false, &summaries)
            .await
            .unwrap();
        assert_eq!(r.verify(FIRST + 77, &trusted).await.unwrap().by, By::Walk);

        close(&store, &signer, &mut hashes, &mut p);
        let trusted = r
            .trusted((FIRST + 200, hashes[200]), false, &summaries)
            .await
            .unwrap();
        for i in [0, 77, 199] {
            let v = r.verify(FIRST + i, &trusted).await.unwrap();
            assert_eq!(
                (v.hash, v.by),
                (hashes[i as usize], By::Period),
                "block {i}"
            );
        }
        // Another summary root: refused, not walked around.
        let mut wrong = summaries.clone();
        *wrong.last_mut().unwrap() = B256::repeat_byte(3);
        let bad = r
            .trusted((FIRST + 200, hashes[200]), false, &wrong)
            .await
            .unwrap();
        assert!(r.verify(FIRST + 77, &bad).await.is_err());
        // Known to exist, but not closed for this light client yet: try again, not a walk.
        let stale = r
            .trusted(
                (FIRST + 200, hashes[200]),
                false,
                &summaries[..summaries.len() - 1],
            )
            .await
            .unwrap();
        let e = r.verify(FIRST + 77, &stale).await.unwrap_err().to_string();
        assert!(e.contains("try again"), "{e}");
        // Known to exist and missing: a failure, not a walk.
        store.remove_soc(signer.address(), period_id(1, 1_700));
        assert!(r.verify(FIRST + 77, &trusted).await.is_err());
    }

    #[tokio::test]
    async fn an_ended_dataset_is_read_from_its_end_record() {
        let (store, signer, hashes, mut p) = chain();
        let r = reader(&store, &signer);
        let (entries, root) = period(&hashes);
        let summaries = summaries(root);
        assert!(r.ended(&summaries).await.is_err());
        let (next, _) = block(FIRST + 200, SLOT0 + SLOTS_PER_PERIOD, hashes[199]);
        let planned = p.period(&next, 1_700, &entries).unwrap();
        p.commit(planned.state.clone());
        store.put(&signer, planned);
        store.put(&signer, p.end(&next).unwrap());

        // Not usable until the light client lists the last period as closed.
        assert!(r.ended(&summaries[..summaries.len() - 1]).await.is_err());
        let last = r.ended(&summaries).await.unwrap();
        assert_eq!(last, (FIRST + 199, hashes[199]));
        let trusted = r.trusted(last, true, &summaries).await.unwrap();
        for i in [0, 199] {
            let v = r.verify(FIRST + i, &trusted).await.unwrap();
            assert_eq!((v.hash, v.by), (hashes[i as usize], By::Period));
        }
        assert!(r.verify(FIRST + 200, &trusted).await.is_err());
    }
}
