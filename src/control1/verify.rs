//! Reading the index back (`docs/control-index.md`, "Client lookup"): `control lookup`, one
//! controller's entries, and `control verify`, everything a head makes a client read. From a
//! Bee node, or from an export directory before anything is uploaded.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use alloy::primitives::{Address, B256, keccak256};
use anyhow::{Context, Result, ensure};

use super::chain::{Chain, Said};
use super::detect::Detector;
use super::layout::{
    BASE, BucketBody, ControllerRecord, Entries, Entry, HeadRecord, PartRecord, bucket_id,
    decode_page, decode_spill_page, head_id, origin_id, pages_file, part_id, spill_pages,
};
use super::{OWNER, layout, read};
use crate::accumulator::{depth_for, root_of};
use crate::addr::export::{self, ExportMeta, Records};
use crate::addr::layout::{MAX_FILE, PAGE_SIZE, UNIT_BLOCKS};
use crate::addr::lookup::newest_update;
use crate::addr::slice::SliceId;
use crate::swarm::bee::Bee;
use crate::swarm::file::file_reference;
use crate::swarm::soc::{self, soc_address};
use ethswarm_verify::addr::cover::fingerprint;
use ethswarm_verify::control1::{KNOWN, KindRule};

/// Where the records are.
pub enum Store {
    Bee(Bee),
    /// An export's chunks and files in memory, by address.
    Export(HashMap<B256, Vec<u8>>),
}

impl Store {
    /// Reads the committed part of the export in `dir`.
    pub fn export(dir: &Path) -> Result<(Self, ExportMeta)> {
        let (meta, end) = export::committed(dir)?;
        ensure!(
            meta.dataset == "control1",
            "{} is an export of {}",
            dir.display(),
            meta.dataset
        );
        let mut all: HashMap<B256, Vec<u8>> = HashMap::new();
        let mut records = Records::open(dir, meta.format, 0, end)?;
        while let Some(r) = records.next_record()? {
            if let Some(old) = all.insert(r.key, r.data) {
                ensure!(
                    old == all[&r.key],
                    "{} is written twice, differently",
                    r.key
                );
            }
        }
        Ok((Self::Export(all), meta))
    }
}

pub struct IndexReader {
    pub store: Store,
    pub owner: Address,
    pub chain_id: u64,
}

impl IndexReader {
    async fn soc_if_any(&self, id: B256) -> Result<Option<Vec<u8>>> {
        let address = soc_address(&id, &self.owner);
        let raw = match &self.store {
            Store::Bee(bee) => bee.get_chunk_if_any(&address).await?,
            Store::Export(m) => m.get(&address).cloned(),
        };
        raw.map(|r| soc::verify(&r, &address, &self.owner))
            .transpose()
    }

    async fn soc(&self, id: B256, what: &str) -> Result<Vec<u8>> {
        self.soc_if_any(id)
            .await
            .with_context(|| format!("reading {what}"))?
            .with_context(|| format!("{what} is not there"))
    }

    async fn file(&self, reference: &B256) -> Result<Vec<u8>> {
        let data = match &self.store {
            Store::Bee(bee) => bee.get_bytes(reference, MAX_FILE).await?,
            Store::Export(m) => m
                .get(reference)
                .cloned()
                .with_context(|| format!("file {reference} is not there"))?,
        };
        ensure!(
            file_reference(&data) == *reference,
            "file {reference} does not hash to its reference"
        );
        Ok(data)
    }

    pub async fn origin(&self) -> Result<HeadRecord> {
        read::origin(&self.soc(origin_id(self.chain_id), "the origin").await?)
    }

    /// The head of `units` units.
    pub async fn head_at(&self, units: u32) -> Result<HeadRecord> {
        let origin = self.origin().await?;
        let n = units
            .checked_sub(origin.units)
            .with_context(|| format!("the index starts at {} units, not {units}", origin.units))?
            as u64;
        let what = format!("head update {n}");
        read::head(
            &origin,
            n,
            &self.soc(head_id(self.chain_id, n), &what).await?,
        )
    }

    /// The newest head for the finalized block `finalized`, with why it is not the one of that
    /// block, if so.
    pub async fn newest_head(&self, finalized: u64) -> Result<(HeadRecord, Option<String>)> {
        let origin = self.origin().await?;
        let aim = ((finalized + 1) / UNIT_BLOCKS).saturating_sub(origin.units as u64);
        let (n, miss) = newest_update(aim, |n| {
            let id = head_id(self.chain_id, n);
            async move {
                Ok(match self.soc_if_any(id).await? {
                    Some(_) => Ok(()),
                    None => Err(format!("head update {n} is not there")),
                })
            }
        })
        .await?;
        let units = u32::try_from(origin.units as u64 + n)?;
        Ok((self.head_at(units).await?, miss))
    }

    async fn part(&self, base: u32, part: SliceId) -> Result<PartRecord> {
        let what = format!("part {part:?} of base {base}");
        let raw = self.soc(part_id(self.chain_id, base, part), &what).await?;
        read::part(base, part, &raw)
    }

    /// Bucket `k`: its payload and its records, from its pages file if it has one, that file
    /// checked whole. Adds the files read to `files`.
    async fn bucket(
        &self,
        rec: &PartRecord,
        k: u32,
        files: &mut u64,
    ) -> Result<(Vec<u8>, Vec<ControllerRecord>)> {
        let what = format!("bucket {k} of part {:?} of base {}", rec.part, rec.base);
        let id = bucket_id(self.chain_id, rec.base, rec.part, k);
        let payload = self.soc(id, &what).await?;
        let records = match read::bucket_record(rec, &payload, k)?.body {
            BucketBody::Inline(records) => records,
            BucketBody::Paged {
                count,
                pages,
                pages_ref,
            } => {
                let file = self.file(&pages_ref).await.context(what.clone())?;
                *files += 1;
                let mut records = Vec::new();
                for p in file.chunks(PAGE_SIZE) {
                    records.extend(decode_page(p)?);
                }
                ensure!(
                    file.len().div_ceil(PAGE_SIZE) == pages as usize
                        && records.len() == count as usize
                        && records.windows(2).all(|w| w[0].fp <= w[1].fp)
                        && pages_file(&records) == file,
                    "{what}: its pages file is not what the record says"
                );
                let inline: usize = records
                    .iter()
                    .map(|r| ControllerRecord::encoded_len(entries_of(r)))
                    .sum();
                ensure!(
                    layout::BucketRecord::INLINE_HEADER + inline > PAGE_SIZE,
                    "{what}: paged, though it fits inline"
                );
                records
            }
        };
        Ok((payload, records))
    }

    /// A record's entries, from its spill file if it has one, checked whole.
    async fn entries(&self, r: ControllerRecord, files: &mut u64) -> Result<Vec<Entry>> {
        let (count, spill_ref) = match r.entries {
            Entries::Inline(es) => return Ok(es),
            Entries::Spilled { count, spill_ref } => (count, spill_ref),
        };
        let file = self.file(&spill_ref).await?;
        *files += 1;
        ensure!(
            file.len().div_ceil(PAGE_SIZE) as u64 == spill_pages(count),
            "spill file {spill_ref} is {} bytes for {count} entries",
            file.len()
        );
        let mut out: Vec<Entry> = Vec::new();
        for (i, p) in file.chunks(PAGE_SIZE).enumerate() {
            let es = decode_spill_page(p, i as u64, count)?;
            ensure!(
                out.last().is_none_or(|l| *l < es[0]),
                "spill file {spill_ref} is out of order at page {i}"
            );
            out.extend(es);
        }
        Ok(out)
    }

    /// What `a` controls as of `head`, as the index says, each entry once.
    pub async fn lookup(&self, a: Address, head: &HeadRecord) -> Result<Found> {
        let h = keccak256(a);
        let mut found = Found::default();
        for p in read::parts(head) {
            let rec = self.part(head.base, p).await?;
            check_covers(head, &rec)?;
            if p == BASE {
                found.unresolved = rec.unresolved;
            }
            let (_, records) = self
                .bucket(&rec, read::bucket(&rec, &a), &mut found.files)
                .await?;
            for r in read::records_of(records, &h) {
                found
                    .entries
                    .extend(self.entries(r, &mut found.files).await?);
            }
        }
        found.entries.sort();
        found.entries.dedup();
        Ok(found)
    }

    /// Reads and checks every part of `head`: each bucket and file, the descriptors' counts
    /// and roots. Every `sample`-th entry (0: none) is handed back with the fingerprint it
    /// was listed under, for [`check_sample`].
    pub async fn verify(&self, head: &HeadRecord, sample: u64) -> Result<Report> {
        let mut report = Report::default();
        let mut parts = read::parts(head);
        parts.reverse();
        let mut end = 0;
        for p in parts {
            let rec = self.part(head.base, p).await?;
            check_covers(head, &rec)?;
            ensure!(
                rec.last_block() > end,
                "part {p:?} ends at block {}, the one before it at {end}",
                rec.last_block()
            );
            end = rec.last_block();
            let mut leaves = Vec::with_capacity(rec.bucket_count as usize);
            let (mut controllers, mut entries) = (0u64, 0u64);
            for k in 0..rec.bucket_count {
                let (payload, records) = self.bucket(&rec, k, &mut report.files).await?;
                leaves.push(keccak256(&payload));
                controllers += records.len() as u64;
                for r in records {
                    let fp = r.fp;
                    for e in self.entries(r, &mut report.files).await? {
                        ensure!(
                            head.kinds.iter().any(|x| x.kind == e.kind),
                            "an entry of kind {}, which the head does not cover",
                            e.kind
                        );
                        if sample > 0 && (report.entries + entries).is_multiple_of(sample) {
                            report.sample.push((p, fp, e));
                        }
                        entries += 1;
                    }
                }
            }
            ensure!(
                (controllers, entries) == (rec.controllers, rec.entries),
                "part {p:?} states {} controllers and {} entries, holds {controllers} and \
                 {entries}",
                rec.controllers,
                rec.entries
            );
            let depth = depth_for(leaves.len());
            ensure!(
                root_of(leaves, depth) == rec.buckets_root,
                "part {p:?}: its buckets do not give its root"
            );
            report.entries += entries;
            report.buckets += rec.bucket_count as u64;
            report.ends.insert(rec.last_block(), rec.last_block_hash);
            report.parts.push(rec);
        }
        ensure!(
            report.ends.get(&head.last_block()) == Some(&head.last_block_hash),
            "the head's last part is not of block {} ({})",
            head.last_block(),
            head.last_block_hash
        );
        Ok(report)
    }
}

fn entries_of(r: &ControllerRecord) -> u64 {
    match &r.entries {
        Entries::Inline(es) => es.len() as u64,
        Entries::Spilled { count, .. } => *count,
    }
}

/// A part covers what its head says: a kind missing from one of them would be missing from
/// the answer unseen.
fn check_covers(head: &HeadRecord, rec: &PartRecord) -> Result<()> {
    ensure!(
        rec.kinds == head.kinds,
        "part {:?} covers {:?}, the head {:?}",
        rec.part,
        rec.kinds,
        head.kinds
    );
    Ok(())
}

#[derive(Debug, Default)]
pub struct Found {
    pub entries: Vec<Entry>,
    /// Contracts the base says it leaves out.
    pub unresolved: u64,
    pub files: u64,
}

#[derive(Debug, Default)]
pub struct Report {
    pub parts: Vec<PartRecord>,
    pub buckets: u64,
    pub entries: u64,
    pub files: u64,
    /// Each part's last block and its hash, to compare with the chain.
    pub ends: BTreeMap<u64, B256>,
    pub sample: Vec<(SliceId, [u8; 8], Entry)>,
}

/// Compares the parts' last blocks with the chain's.
pub async fn check_chain<C: Chain>(chain: &C, report: &Report) -> Result<()> {
    for (n, hash) in &report.ends {
        let b = chain.block(*n).await?;
        ensure!(
            b.hash == *hash,
            "block {n} is {}, the index says {hash}",
            b.hash
        );
    }
    Ok(())
}

/// Whether this build knows `kind` by the rule `covered` states for it. By another rule its
/// entries would be judged wrongly.
pub fn knows(covered: &[KindRule], kind: u8) -> bool {
    let rule = covered.iter().find(|k| k.kind == kind);
    rule.is_some_and(|k| KNOWN.contains(k))
}

/// So many contracts whose `owner()` a node does not run, and none that it does, are the
/// node's failure: fewer may be the contracts' own.
const NONE_RAN_MIN: usize = 5;

/// Reads the sampled entries' contracts at the block their part ends with: a controller with
/// the entry's fingerprint must control each. The node needs those blocks' state. An owner is
/// an event's word, which the contract may not stand by: how many `owner()` contradicts is
/// returned, and no error; with it, how many entries are left
/// unchecked: the node did not run `owner()` to its end, or this build does not know the rule.
/// An error if it ran none and [`NONE_RAN_MIN`] contracts or more were asked.
pub async fn check_sample<C: Chain>(chain: &C, report: &Report) -> Result<(u64, u64)> {
    let (mut contradicted, mut unchecked) = (0, 0);
    let (mut ran, mut stopped) = (false, BTreeSet::new());
    for (p, fp, e) in &report.sample {
        let rec = report
            .parts
            .iter()
            .find(|r| r.part == *p)
            .context("a sampled part")?;
        let at = rec.last_block_hash;
        if !knows(&rec.kinds, e.kind) {
            unchecked += 1;
            continue;
        }
        if e.kind == OWNER {
            let same = match chain.owner(at, e.contract).await? {
                Said::Owner(a) => fingerprint(&keccak256(a)) == *fp,
                Said::Nothing => false,
                Said::NotRun(why) => {
                    tracing::warn!("owner() of {}: {why}", e.contract);
                    unchecked += 1;
                    stopped.insert(e.contract);
                    continue;
                }
            };
            ran = true;
            contradicted += u64::from(!same);
            continue;
        }
        let d = Detector::ALL
            .into_iter()
            .find(|d| d.kind() == e.kind)
            .with_context(|| format!("kind {} is not one this build reads", e.kind))?;
        let r = d
            .read(|slot| chain.slot(at, e.contract, slot))
            .await
            .with_context(|| format!("reading {} at block {}", e.contract, rec.last_block()))?;
        ensure!(
            r.is_some_and(|r| {
                r.controllers
                    .iter()
                    .any(|a| fingerprint(&keccak256(a)) == *fp)
            }),
            "{} (kind {}) has no controller with the fingerprint it is listed under at block {}",
            e.contract,
            e.kind,
            rec.last_block()
        );
    }
    // Some contracts never end; that none did is the node.
    ensure!(
        ran || stopped.len() < NONE_RAN_MIN,
        "{} contracts with an owner sampled, and the node ran owner() of none to its end",
        stopped.len()
    );
    Ok((contradicted, unchecked))
}
