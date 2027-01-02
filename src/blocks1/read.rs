//! Reading blocks1 back and verifying it (`docs/blocks1.md`, "Reading a header"): a header
//! from its period record and `historical_summaries`, or by walking parent hashes from a
//! finalized header the light client verified; then its body and receipts against it.
//!
//! The decisions and checks are `ethswarm_verify::blocks1::read`'s, which the browser's
//! wasm module runs too; this module does the reads they ask for.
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
//! against it starts from the nearest one above its block instead of from the trusted block.
//! A kept header was checked along the chain to the trusted block; one is never taken from
//! another `Trusted`. Blocks proven by their period record are not kept.

use std::sync::Mutex;

use alloy::consensus::{Header, ReceiptEnvelope};
use alloy::primitives::{Address, B256};
use anyhow::{Context, Result, bail, ensure};
use ethswarm_verify::blocks1::read::{self as check, Need, Route};

use super::beacon::{BeaconEras, SLOTS_PER_PERIOD};
use super::codec::FileRef;
use super::layout::{
    EndRecord, GroupRecord, HeaderRecord, OriginRecord, PeriodRecord, end_id, group_id, header_id,
    origin_id, period_id,
};
use super::receipts;
use crate::chain::{Body, check_body};
use crate::swarm::file::{ChunkSource, read_leaf, read_leaves};
use crate::swarm::soc::{self, soc_address};

/// The largest body, receipts or group file read whole.
const MAX_FILE: u64 = 64 << 20;

/// What the light client (`lc1`) has verified, which every check ends at, with the headers
/// verified against it. Made by [`Reader::trusted`], which reads the trusted block's header
/// record and the origin once for every block verified against it.
pub struct Trusted {
    inner: Mutex<check::Trusted>,
    /// The dataset it was read from: a `Trusted` serves only the reader that made it.
    owner: Address,
    chain_id: u64,
}

impl Trusted {
    fn with<T>(&self, f: impl FnOnce(&mut check::Trusted) -> T) -> T {
        f(&mut self.inner.lock().expect("not poisoned"))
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

    /// A body or receipts file, unpacked as its record says (`docs/blocks1.md`,
    /// "Compression"): the bytes its header's roots are checked against.
    async fn file(&self, f: FileRef) -> Result<Vec<u8>> {
        let root = f.reference;
        let mut out = Vec::new();
        read_leaves(&self.src, root, MAX_FILE, 16, &mut |leaf| {
            out.extend(leaf);
            Ok(())
        })
        .await
        .with_context(|| format!("file {root}"))?;
        f.codec.decode(out).with_context(|| format!("file {root}"))
    }

    pub async fn origin(&self) -> Result<OriginRecord> {
        OriginRecord::decode(
            &self
                .soc(origin_id(self.chain_id))
                .await
                .context("reading the origin")?,
        )
    }

    async fn record_payload(&self, n: u64) -> Result<Vec<u8>> {
        self.soc(header_id(self.chain_id, n))
            .await
            .with_context(|| format!("reading header record {n}"))
    }

    /// Header record `n`, decoded and checked to hold block `n` under the anchor its era
    /// needs. Not yet tied to the chain: that is [`Reader::verify`]'s.
    pub async fn record(&self, n: u64) -> Result<(HeaderRecord, Header, B256)> {
        let (rec, hash) = check::header_record(&self.eras, n, &self.record_payload(n).await?)?;
        let header = rec.header.clone();
        Ok((rec, header, hash))
    }

    /// What every check against `finalized` ends at: a block the light client verified that
    /// the dataset holds, or `ended` the last block [`Reader::ended`] verified. Reads its header
    /// record, checked against the hash, and the origin, once.
    pub async fn trusted(
        &self,
        finalized: (u64, B256),
        ended: bool,
        block_summary_roots: &[B256],
    ) -> Result<Trusted> {
        let payload = self.record_payload(finalized.0).await.with_context(|| {
            format!(
                "block {}, which checks end at, is not in blocks1 (yet)",
                finalized.0
            )
        })?;
        let first_block = self.origin().await?.first_block;
        let mut inner =
            check::Trusted::new(self.eras.clone(), finalized, &payload, ended, first_block)?;
        inner.set_summaries(block_summary_roots.to_vec());
        Ok(Trusted {
            inner: Mutex::new(inner),
            owner: self.owner,
            chain_id: self.chain_id,
        })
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
        let header = self.record_payload(end.last_block).await?;
        let (rec, _) = check::header_record(&self.eras, end.last_block, &header)?;
        let slot = self.eras.slot_of(rec.header.timestamp)?;
        let period = slot / SLOTS_PER_PERIOD;
        ensure!(
            period == end.last_period,
            "the end record names period {} for block {}, which is in period {period}",
            end.last_period,
            end.last_block
        );
        // Not listed yet: no need to read the period record to say so. Before Capella no
        // summaries ever list it.
        let index = period
            .checked_sub(self.eras.capella_period)
            .with_context(|| {
                format!(
                    "the dataset ended in period {period}, before Capella: no summaries list it"
                )
            })?;
        let listed = (index as usize) < block_summary_roots.len();
        ensure!(
            listed,
            "the dataset ended in period {period}, which the light client does not list as \
             closed yet: try again later"
        );
        let (period_rec, leaf) = self.period_entry(period, slot).await?;
        check::check_end(
            &self.eras,
            &end,
            &header,
            &period_rec,
            &leaf,
            block_summary_roots,
        )?
        .with_context(|| {
            format!(
                "the dataset ended in period {period}, which the light client does not \
                 list as closed yet: try again later"
            )
        })
    }

    /// Block `n`'s header, verified: by its period record if its period is closed and the
    /// record exists, else by walking parent hashes from the finalized block.
    pub async fn verify(&self, n: u64, trusted: &Trusted) -> Result<Verified> {
        ensure!(
            (trusted.owner, trusted.chain_id) == (self.owner, self.chain_id),
            "a Trusted made by the reader of owner {} on chain {}",
            trusted.owner,
            trusted.chain_id
        );
        let (finalized, first_block) = trusted.with(|t| (t.finalized().0, t.first_block()));
        ensure!(
            n <= finalized,
            "block {n} is after the finalized block {finalized}"
        );
        ensure!(
            n >= first_block,
            "block {n} is before the dataset's first block {first_block}"
        );
        let (record, header, hash) = self.record(n).await?;
        let mut route = trusted.with(|t| t.route(n, &record))?;
        // A Gloas block: its entry is at the next block's slot, which that block's header
        // record gives (it exists: `n` is below the trusted block).
        let mut child = None;
        if let Route::Child { number } = route {
            let payload = self.record_payload(number).await?;
            route = trusted.with(|t| t.route_child(n, &record, &payload))?;
            child = Some(payload);
        }
        match route {
            Route::Period { period, slot, .. } => {
                // Its record is known to exist: a record or proof that is missing, or does
                // not hold, is a failure, not a reason to walk.
                let (rec, leaf) = self.period_entry(period, slot).await?;
                trusted.with(|t| match &child {
                    Some(child) => t.check_period_child(&record, &hash, child, &rec, &leaf),
                    None => t.check_period(&record, &hash, &rec, &leaf),
                })?;
                return Ok(Verified {
                    hash,
                    header,
                    record,
                    by: By::Period,
                });
            }
            Route::StaleSummaries { period } => bail!(
                "period {period}, whose record proves block {n}, is not closed for the light \
                 client yet, though its record is out: try again with newer \
                 historical_summaries"
            ),
            Route::Child { number } => bail!("block {n}: header record {number} asked for twice"),
            Route::OutOfWindow => bail!("block {n} is outside the dataset's window"),
            Route::Walk => {}
        }
        loop {
            match trusted.with(|t| t.walk(n, hash, header.parent_hash))? {
                Need::Done => break,
                Need::Group(g) => {
                    let rec = GroupRecord::decode(&self.soc(group_id(self.chain_id, g)).await?, g)?;
                    let file = self.file(FileRef::plain(rec.headers_ref)).await?;
                    trusted.with(|t| t.feed_group(g, &rec, &file))?;
                }
                Need::Header(m) => {
                    let payload = self.record_payload(m).await?;
                    trusted.with(|t| t.feed_header(m, &payload))?;
                }
            }
        }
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
        let leaf = read_leaf(&self.src, rec.proofs_ref, check::entry_leaf(slot).0)
            .await
            .with_context(|| format!("period {period} proofs"))?;
        Ok((rec, leaf))
    }

    /// The body of a verified block, checked against its header.
    pub async fn body(&self, v: &Verified) -> Result<Body> {
        let data = self.file(v.record.body).await?;
        let body = ethswarm_verify::blocks1::body::decode_body(
            &data,
            ethswarm_verify::blocks1::max_transactions(&v.header),
        )?;
        check_body(&v.header, &body)?;
        Ok(body)
    }

    /// The receipts of a verified block, their blooms rebuilt, checked against its header.
    pub async fn receipts(&self, v: &Verified) -> Result<Vec<ReceiptEnvelope>> {
        // Bound by the header's gas (the body is not read here); the browser's module bounds
        // them by its checked body's count.
        let r = receipts::decode(
            &self.file(v.record.receipts).await?,
            ethswarm_verify::blocks1::max_transactions(&v.header),
        )?;
        receipts::check(&v.header, &r)?;
        Ok(r)
    }
}

#[cfg(test)]
mod tests {
    use super::super::beacon::Entry;
    use super::super::beacon::{Fork, VectorTree, branch_root};
    use super::super::layout::GROUP_BLOCKS;
    use super::super::publish::tests::{SLOT0, block};
    use super::super::publish::{Planned, Publisher, State};
    use super::*;
    use alloy::primitives::keccak256;
    use alloy::signers::local::PrivateKeySigner;
    use std::collections::HashMap;
    use std::sync::Arc;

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

    /// With room for a few headers only, a walk still ends: the cache evicts from above,
    /// never the header the walk stands on.
    #[tokio::test]
    async fn a_walk_ends_with_a_full_cache() {
        let (store, signer, hashes, _) = chain();
        let r = reader(&store, &signer);
        let top = (FIRST + 199, hashes[199]);
        // Below 66 (a group, the trusted block and one more) a limit is raised to 66.
        for limit in [66, 70, 200] {
            let trusted = r.trusted(top, false, &[]).await.unwrap();
            trusted.inner.lock().unwrap().set_limit(limit);
            // Down, and then back up into a group above everything else kept.
            for n in [
                FIRST + 150,
                FIRST + 40,
                FIRST,
                FIRST + 190,
                FIRST + 150,
                FIRST + 60,
            ] {
                let v = r.verify(n, &trusted).await.unwrap();
                assert_eq!(
                    v.hash,
                    hashes[(n - FIRST) as usize],
                    "limit {limit}, block {n}"
                );
            }
        }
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

    /// First slot of mainnet's first Gloas period, 1,975.
    const GLOAS0: u64 = 1_975 * SLOTS_PER_PERIOD;

    /// A Gloas period's proofs from a made-up beacon chain: at the slot of each block (offsets
    /// `slots`, hashes `hashes`) a beacon block whose bid builds on the block before it
    /// (`before` for the first). Returns the entries and the period's `block_summary_root`.
    fn gloas_period(slots: &[usize], hashes: &[B256], before: B256) -> (Vec<Option<Entry>>, B256) {
        let branch: Vec<B256> = (0..14u64).map(|i| keccak256(i.to_be_bytes())).collect();
        let mut roots: Vec<B256> = (0..SLOTS_PER_PERIOD)
            .map(|i| keccak256((i + 7).to_be_bytes()))
            .collect();
        for (i, slot) in slots.iter().enumerate() {
            let parent = if i == 0 { before } else { hashes[i - 1] };
            roots[*slot] = branch_root(&parent, &branch, Fork::Gloas.execution_gindex()).unwrap();
        }
        let tree = VectorTree::new(&roots);
        let mut entries = vec![None; SLOTS_PER_PERIOD as usize];
        for slot in slots {
            entries[*slot] = Some(Entry {
                beacon_block_root: roots[*slot],
                roots_branch: tree.branch(*slot),
                execution_branch: branch.clone(),
            });
        }
        (entries, tree.root())
    }

    /// Sixty blocks at the end of period 1,975 (Gloas), the slot of offset 8,110 without one
    /// (a withheld payload, or a missed slot) and none after offset 8,160, then three blocks
    /// in period 1,976: period 1,975's record is out, 1,976's is not. Returns the store, the
    /// owner, the blocks' hashes, period 1,975's `block_summary_root` and the publisher.
    fn gloas_chain() -> (Store, PrivateKeySigner, Vec<B256>, B256, Publisher) {
        let signer = PrivateKeySigner::from_bytes(&B256::repeat_byte(5)).unwrap();
        let store = Store::default();
        let mut p = Publisher::new(1, State::default()).unwrap();
        let before = B256::repeat_byte(0xaa);
        let slots: Vec<usize> = (8_100..=8_160).filter(|s| *s != 8_110).collect();
        let (mut parent, mut hashes) = (before, Vec::new());
        let publish = |p: &mut Publisher, n: u64, slot: u64, parent: B256| {
            let (h, b) = block(n, slot, parent);
            let planned = p.block(&h, &b, &[]).unwrap();
            p.commit(planned.state.clone());
            store.put(&signer, planned);
            h.hash_slow()
        };
        for (i, slot) in slots.iter().enumerate() {
            parent = publish(&mut p, FIRST + i as u64, GLOAS0 + *slot as u64, parent);
            hashes.push(parent);
        }
        let (entries, root) = gloas_period(&slots, &hashes, before);
        let (next, _) = block(FIRST + 60, GLOAS0 + SLOTS_PER_PERIOD, parent);
        let planned = p.period(&next, 1_975, &entries).unwrap();
        p.commit(planned.state.clone());
        store.put(&signer, planned);
        for i in 0..3 {
            parent = publish(
                &mut p,
                FIRST + 60 + i,
                GLOAS0 + SLOTS_PER_PERIOD + i,
                parent,
            );
            hashes.push(parent);
        }
        (store, signer, hashes, root, p)
    }

    /// The Gloas chain for the Node test (`js/test/blocks1.test.mjs`): its chunks as in
    /// [`node_fixture`] (tag 0), then 0xff, the owner, period 1,975's `block_summary_root`
    /// and the hashes of blocks FIRST..=FIRST+62.
    fn gloas_node_fixture() -> Vec<u8> {
        let (store, signer, hashes, root, _) = gloas_chain();
        let mut out = Vec::new();
        put_chunks(store.0.lock().unwrap().iter().collect(), &mut out, 0);
        out.push(0xff);
        out.extend(signer.address().as_slice());
        out.extend(root.as_slice());
        hashes.iter().for_each(|h| out.extend(h.as_slice()));
        out
    }

    #[test]
    fn the_gloas_node_fixture_is_current() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/crates/wasm/tests/blocks1-gloas-store.bin"
        );
        if std::env::var_os("E2S_REGENERATE").is_some() {
            std::fs::write(path, gloas_node_fixture()).unwrap();
        }
        assert!(
            std::fs::read(path).unwrap() == gloas_node_fixture(),
            "{path} is stale: E2S_REGENERATE=1 cargo test blocks1::read"
        );
    }

    #[tokio::test]
    async fn a_gloas_block_is_proven_by_the_next_blocks_entry() {
        let (store, signer, hashes, root, p) = gloas_chain();
        let mut summaries = vec![B256::ZERO; (1_975 - 758) as usize];
        summaries.push(root);
        let r = reader(&store, &signer);
        let top = (FIRST + 62, hashes[62]);
        let trusted = r.trusted(top, false, &summaries).await.unwrap();
        // Every block whose next block is in period 1,975 is proven by that block's entry.
        for i in [0, 9, 10, 58] {
            let v = r.verify(FIRST + i, &trusted).await.unwrap();
            assert_eq!((v.hash, v.by), (hashes[i as usize], By::Period), "{i}");
        }
        // The period's last block is proven by the first block of period 1,976, whose record
        // is not out: walked to, as the blocks of 1,976 are.
        for i in [59, 60, 62] {
            let v = r.verify(FIRST + i, &trusted).await.unwrap();
            assert_eq!((v.hash, v.by), (hashes[i as usize], By::Walk), "{i}");
        }
        // Another summary root is refused, not walked around; a list without the period is
        // stale.
        let mut wrong = summaries.clone();
        *wrong.last_mut().unwrap() = B256::repeat_byte(3);
        let bad = r.trusted(top, false, &wrong).await.unwrap();
        assert!(r.verify(FIRST + 9, &bad).await.is_err());
        let stale = r
            .trusted(top, false, &summaries[..summaries.len() - 1])
            .await
            .unwrap();
        let e = r.verify(FIRST + 9, &stale).await.unwrap_err().to_string();
        assert!(e.contains("try again"), "{e}");

        // What the checks refuse. A block's own slot's entry proves its parent, never itself.
        let eras = BeaconEras::mainnet();
        let (rec9, _, hash9) = r.record(FIRST + 9).await.unwrap();
        let (rec10, _, hash10) = r.record(FIRST + 10).await.unwrap();
        let slot = |rec: &HeaderRecord| eras.slot_of(rec.header.timestamp).unwrap();
        let (period_rec, leaf) = r.period_entry(1_975, slot(&rec10)).await.unwrap();
        let entry = |n, hash: &B256, own, at| {
            check::check_child_entry(&eras, &period_rec, &leaf, n, hash, own, at, &root)
        };
        entry(FIRST + 9, &hash9, slot(&rec9), slot(&rec10)).unwrap();
        assert!(entry(FIRST + 10, &hash10, slot(&rec10), slot(&rec10)).is_err());
        assert!(entry(FIRST + 10, &hash10, slot(&rec9), slot(&rec10)).is_err());
        let own = check::check_entry(
            &eras,
            &period_rec,
            &leaf,
            FIRST + 10,
            &hash10,
            slot(&rec10),
            &root,
        );
        assert!(format!("{:#}", own.unwrap_err()).contains("Gloas block"));
        // A header record that does not follow the block is not taken as its next block.
        let payload = |n| r.record_payload(n);
        let (p10, p11) = (
            payload(FIRST + 10).await.unwrap(),
            payload(FIRST + 11).await.unwrap(),
        );
        trusted.with(|t| {
            assert_eq!(
                t.route(FIRST + 9, &rec9).unwrap(),
                Route::Child { number: FIRST + 10 }
            );
            assert!(matches!(
                t.route_child(FIRST + 9, &rec9, &p10).unwrap(),
                Route::Period { period: 1_975, .. }
            ));
            assert!(t.route_child(FIRST + 9, &rec9, &p11).is_err());
            assert!(
                t.check_period_child(&rec9, &hash9, &p11, &period_rec, &leaf)
                    .is_err()
            );
            // A block's own period record check is not a Gloas block's.
            assert!(t.check_period(&rec9, &hash9, &period_rec, &leaf).is_err());
        });
        // No dataset ends after a Gloas block: the publisher refuses, and so does the reader
        // of an end record that names one (here period 1,975's last block, signed by the
        // owner, its period listed and its record out).
        assert!(p.can_end().is_err());
        let end = EndRecord {
            last_block: FIRST + 59,
            last_block_hash: hashes[59],
            last_period: 1_975,
        };
        let soc = soc::sign(&signer, end_id(1), end.encode().unwrap()).unwrap();
        let address = soc_address(&end_id(1), &signer.address());
        store.0.lock().unwrap().insert(address, soc.wire());
        let e = r.ended(&summaries).await.unwrap_err();
        // `check_end`'s own refusal, before any entry is looked at.
        assert!(
            format!("{e:#}").contains("the end record names block"),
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
        // Summaries that do not list the period yet: said before the period record is read.
        let gone = Store(Arc::new(Mutex::new(store.0.lock().unwrap().clone())));
        gone.remove_soc(signer.address(), period_id(1, 1_700));
        let err = reader(&gone, &signer)
            .ended(&summaries[..summaries.len() - 1])
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("try again later"), "{err}");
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

    fn put_chunks(m: Vec<(&B256, &Vec<u8>)>, out: &mut Vec<u8>, tag: u8) {
        let mut m = m;
        m.sort();
        for (a, w) in m {
            out.push(tag);
            out.extend(a.as_slice());
            out.extend((w.len() as u32).to_le_bytes());
            out.extend(w);
        }
    }

    /// The Node test's blocks1 (`crates/wasm/js/test/blocks1.test.mjs`): the 200 blocks of
    /// [`chain`] (tag 0); what [`close`] adds (period 1,700's record and block 200) and what
    /// an end after block 199 adds instead (the period record and the end record), tagged 1
    /// for the closed chain only, 2 for the ended one only, 3 for both, 4 the tip records of
    /// blocks 200 to 203 on top of block 199 and a forged one (203's header under the hash
    /// `0xf0…`); each chunk `tag ‖ address ‖ length (u32 LE) ‖ wire`. Then `0xff`, the owner
    /// (20 bytes), the period's `block_summary_root`, every block's hash (201) and the five
    /// tips' hashes.
    fn node_fixture() -> Vec<u8> {
        let (store, signer, mut hashes, p) = chain();
        let base = store.0.lock().unwrap().clone();
        let (entries, root) = period(&hashes);

        let ended = Store::default();
        let mut pe = p.clone();
        let (next, _) = block(FIRST + 200, SLOT0 + SLOTS_PER_PERIOD, hashes[199]);
        let planned = pe.period(&next, 1_700, &entries).unwrap();
        pe.commit(planned.state.clone());
        ended.put(&signer, planned);
        ended.put(&signer, pe.end(&next).unwrap());

        let closed = Store::default();
        let mut po = p;
        assert_eq!(close(&closed, &signer, &mut hashes, &mut po), root);

        let (closed, ended) = (closed.0.lock().unwrap(), ended.0.lock().unwrap());
        let mut out = Vec::new();
        put_chunks(base.iter().collect(), &mut out, 0);
        fn only<'a>(
            base: &HashMap<B256, Vec<u8>>,
            a: &'a HashMap<B256, Vec<u8>>,
            b: &HashMap<B256, Vec<u8>>,
        ) -> Vec<(&'a B256, &'a Vec<u8>)> {
            a.iter()
                .filter(|(k, _)| !base.contains_key(*k) && !b.contains_key(*k))
                .collect()
        }
        put_chunks(only(&base, &closed, &ended), &mut out, 1);
        put_chunks(only(&base, &ended, &closed), &mut out, 2);
        put_chunks(
            closed
                .iter()
                .filter(|(k, _)| !base.contains_key(*k) && ended.contains_key(*k))
                .collect(),
            &mut out,
            3,
        );
        // Tip records of four head blocks after block 199 (docs/explorer-live.md), tag 4.
        let mut tip_store = HashMap::new();
        let mut parent = hashes[199];
        let mut tips = Vec::new();
        for i in 200..205 {
            let (h, _) = if i < 204 {
                block(FIRST + i, SLOT0 + i, parent)
            } else {
                // Forged: block 203's header filed under another hash, signed by the owner.
                block(FIRST + 203, SLOT0 + 203, tips[2])
            };
            parent = if i < 204 {
                h.hash_slow()
            } else {
                B256::repeat_byte(0xf0)
            };
            let id = super::super::layout::tip_id(1, &parent);
            let record = super::super::layout::TipRecord {
                header: h,
                body: FileRef::plain(B256::ZERO),
                receipts: FileRef::plain(B256::ZERO),
            };
            let soc = soc::sign(&signer, id, record.encode().unwrap()).unwrap();
            tip_store.insert(soc_address(&id, &signer.address()), soc.wire());
            tips.push(parent);
        }
        put_chunks(tip_store.iter().collect(), &mut out, 4);
        out.push(0xff);
        out.extend(signer.address().as_slice());
        out.extend(root.as_slice());
        hashes.iter().for_each(|h| out.extend(h.as_slice()));
        tips.iter().for_each(|h| out.extend(h.as_slice()));
        out
    }

    #[test]
    fn the_node_fixture_is_current() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/crates/wasm/tests/blocks1-store.bin"
        );
        if std::env::var_os("E2S_REGENERATE").is_some() {
            std::fs::write(path, node_fixture()).unwrap();
        }
        assert!(
            std::fs::read(path).unwrap() == node_fixture(),
            "{path} is stale: E2S_REGENERATE=1 cargo test blocks1::read"
        );
    }
}
