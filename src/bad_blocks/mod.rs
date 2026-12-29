//! `bad-blocks`: a small blocks1 catalogue whose blocks fail verification, one per check the
//! explorer makes, for testing its error pages by hand (`docs/bad-blocks.md`).
//!
//! It copies honest header records of a closed period of a dataset the node holds and signs
//! them under keys of its own, one record altered per case. The altered files are new; honest
//! ones are named where they are, not copied. Only for a test stack (`GET /wallet` reports
//! chain 1337: Wasp, bee-factory).
//!
//! Every run is a resume: the keys follow from the given key, the source, the period and [`SET`], every
//! byte from the honest records, so a second run writes the same chunks again. After the
//! upload each case is read back as the explorer reads it and must fail as it says.

mod cases;
mod output;
#[cfg(test)]
mod tests;

use std::path::PathBuf;

use alloy::consensus::ReceiptEnvelope;
use alloy::primitives::{Address, B256, keccak256};
use alloy::signers::local::PrivateKeySigner;
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;

use crate::blocks1::beacon::{
    ENTRY_SIZE, Entry, ROOTS_BRANCH_SUMMARIES, SLOTS_PER_PERIOD, branch_root,
};
use crate::blocks1::layout::{
    EndRecord, HeaderRecord, OriginRecord, PeriodRecord, end_id, header_id, origin_id, period_id,
};
use crate::blocks1::read::{Reader, Verified};
use crate::blocks1::receipts;
use crate::chain::Body;
use crate::swarm::bee::{BEE_FACTORY_CHAIN, Bee};
use crate::swarm::file::{read_leaf, read_leaves};
use crate::swarm::soc;
use cases::{Case, Expect, Forged};
use ethswarm_verify::blocks1::read::entry_leaf;

/// The version of the case set, part of the keys: bump it when a case's bytes change:
/// a run that finds a record of its own with other content stops ([`Builder::record`]).
const SET: u32 = 1;
/// Ethereum mainnet, the only chain blocks1 knows.
const CHAIN: u64 = 1;
/// How far below the period's last block cases are placed at most.
const SEARCH: u64 = 256;
/// The largest proofs file read: one entry per slot.
const MAX_PROOFS: u64 = SLOTS_PER_PERIOD * ENTRY_SIZE as u64;

#[derive(clap::Args)]
pub struct Args {
    /// Owner of the honest blocks1 dataset on --bee that blocks are copied from.
    #[arg(long)]
    source: Address,
    /// The beacon period the main cases are taken from. It and the two before it must be
    /// closed (their period records published) in the source.
    #[arg(long)]
    period: u64,
    /// The explorer config to start from (explorer/configs/mainnet.json): its light client,
    /// anchor and other datasets stay, blocks1 gets the bad segments below its own.
    #[arg(long)]
    config: PathBuf,
    /// Where config.json (for E2S_CONFIG of explorer/build.sh), cases.html and cases.json go.
    #[arg(long)]
    out: PathBuf,
    /// An immutable batch on --bee (default: the test node's first usable one).
    #[arg(long)]
    batch: Option<B256>,
    /// Private key the catalogue's signers are derived from: a test key, used for nothing else.
    #[arg(long, env = "ETH2SWARM_KEY", hide_env_values = true)]
    key: String,
}

/// An honest block, verified, with all it takes to alter it.
pub(crate) struct Honest {
    pub v: Verified,
    pub body: Body,
    pub receipts: Vec<ReceiptEnvelope>,
}

/// An honest period.
struct Period {
    rec: PeriodRecord,
    /// `block_summary_root`s up to this period, its own (from its last block's entry) last.
    /// The source is taken at its word here; the explorer takes them from its light client.
    summaries: Vec<B256>,
}

/// One dataset of the catalogue: blocks `first` to `last` under a key of its own.
pub(crate) struct Segment {
    pub owner: Address,
    pub first: u64,
    pub last: u64,
    pub cases: Vec<Placed>,
}

/// A case at its block, and what reading it back said.
pub(crate) struct Placed {
    pub case: Case,
    pub block: u64,
    pub said: String,
}

pub async fn run(bee: &Bee, a: Args) -> Result<()> {
    let key: PrivateKeySigner = (a.key.trim().parse().ok())
        .context("the key (--key, ETH2SWARM_KEY) is not a private key")?;
    let base: Value = serde_json::from_slice(
        &std::fs::read(&a.config).with_context(|| format!("reading {}", a.config.display()))?,
    )
    .with_context(|| format!("{} is not JSON", a.config.display()))?;
    // All that can be refused without the catalogue, before anything is uploaded.
    let own = output::own_segments(&base, async |owner| {
        Ok(Reader::new(bee.clone(), owner, CHAIN)?
            .origin()
            .await?
            .first_block)
    })
    .await?;
    std::fs::create_dir_all(&a.out).with_context(|| format!("creating {}", a.out.display()))?;
    let segments = build(bee, a.source, a.period, a.batch, &key).await?;
    let last = segments.last().context("no segments")?.last;
    let above = output::above(&own, last);
    let write = |name: &str, text: String| {
        let p = a.out.join(name);
        std::fs::write(&p, text).with_context(|| format!("writing {}", p.display()))
    };
    write("config.json", output::config(base, &segments, above)?)?;
    write("cases.json", output::json(&segments)?)?;
    write("cases.html", output::html(&segments))?;
    for s in &segments {
        println!("blocks {} to {} under {:#x}", s.first, s.last, s.owner);
        for p in &s.cases {
            println!("  {}  {:<18} {}", p.block, p.case.id(), p.said);
        }
    }
    println!(
        "every case reads back as it should; config.json, cases.json and cases.html are in {}",
        a.out.display()
    );
    Ok(())
}

/// Uploads the catalogue and reads every case back. The segments, oldest first.
pub(crate) async fn build(
    bee: &Bee,
    source: Address,
    period: u64,
    batch: Option<B256>,
    key: &PrivateKeySigner,
) -> Result<Vec<Segment>> {
    let chain = bee.wallet_chain().await?;
    ensure!(
        chain == BEE_FACTORY_CHAIN,
        "{} is on chain {chain}: bad blocks go only to a test stack (chain {BEE_FACTORY_CHAIN}: \
         Wasp, bee-factory)",
        bee.base_url()
    );
    let batch = match batch {
        Some(b) => b,
        None => bee.default_batch("--batch").await?,
    };
    bee.immutable_batch(&batch, "--batch").await?;
    let b = Builder {
        bee,
        batch,
        source: Reader::new(bee.clone(), source, CHAIN)?,
    };
    let keys = Keys {
        master: key,
        source,
        period,
    };
    let earlier = |n: u64| period.checked_sub(n).context("--period is too low");
    Ok(vec![
        b.small(Case::OriginHash, earlier(2)?, &keys).await?,
        b.small(Case::EndHash, earlier(1)?, &keys).await?,
        b.main(period, &keys).await?,
    ])
}

/// What a catalogue's bytes follow from, besides the honest records: its keys are derived from
/// all of it, since a key signs one blocks1 dataset only.
struct Keys<'a> {
    master: &'a PrivateKeySigner,
    source: Address,
    /// `--period`, whichever period the dataset itself is in.
    period: u64,
}

impl Keys<'_> {
    /// The key of the dataset named `role`.
    fn of(&self, role: &str) -> Result<PrivateKeySigner> {
        let mut seed = self.master.to_bytes().to_vec();
        let Self { source, period, .. } = self;
        seed.extend(format!("eth2swarm bad-blocks {SET} {source:#x} {period} {role}").bytes());
        PrivateKeySigner::from_bytes(&keccak256(seed)).context("deriving a key")
    }
}

struct Builder<'a> {
    bee: &'a Bee,
    batch: B256,
    source: Reader<Bee>,
}

impl Builder<'_> {
    async fn file(&self, data: Vec<u8>) -> Result<B256> {
        self.bee.upload_file(&self.batch, data).await
    }

    /// The chunk at `address`, or `None`. A 404, the usual answer here, is taken at once; any
    /// other failure is asked again, Bee's 500 for a chunk it lacks or cannot reach included.
    async fn there(&self, address: &B256) -> Result<Option<Vec<u8>>> {
        match self.bee.clone().with_retries(1).get_chunk(address).await {
            Ok(wire) => Ok(Some(wire)),
            Err(e) if is_404(&e) => Ok(None),
            Err(_) => self.bee.get_chunk_if_any(address).await,
        }
    }

    /// Puts a record, unless one with other content is there. Sure on Wasp only: a Bee answers
    /// for a chunk it cannot reach as for one that does not exist.
    async fn record(&self, key: &PrivateKeySigner, id: B256, payload: Vec<u8>) -> Result<()> {
        let s = soc::sign(key, id, payload)?;
        // Wasp would replace it without a word.
        let at = soc::soc_address(&id, &key.address());
        if let Some(there) = self.there(&at).await? {
            ensure!(
                there == s.wire(),
                "record {id} of {:#x} is there with other content: the code or the source has \
                 changed since it was written. Raise SET (src/bad_blocks/mod.rs) or use another key",
                key.address()
            );
        }
        self.bee.upload_soc(&self.batch, &key.address(), &s).await?;
        Ok(())
    }

    async fn period(&self, p: u64) -> Result<Period> {
        let rec = (self.source.period_record(p).await)
            .with_context(|| format!("the source has no record of period {p}"))?;
        let (last, _, _) = self.source.record(rec.last_block).await?;
        let eras = self.source.eras();
        let slot = eras.slot_of(last.header.timestamp)?;
        let fork = eras.fork_at(slot).context("a slot before Bellatrix")?;
        let (leaf, at) = entry_leaf(slot);
        let leaf = read_leaf(self.bee, rec.proofs_ref, leaf)
            .await
            .with_context(|| format!("period {p}'s proofs file"))?;
        let entry = (leaf.get(at..at + ENTRY_SIZE)).context("a short proofs file")?;
        let entry = Entry::decode(entry, rec.anchor, fork)?
            .with_context(|| format!("period {p} has no entry for its last block"))?;
        ensure!(entry.roots_branch.len() == ROOTS_BRANCH_SUMMARIES);
        let root = branch_root(
            &entry.beacon_block_root,
            &entry.roots_branch,
            SLOTS_PER_PERIOD + slot % SLOTS_PER_PERIOD,
        )?;
        let before = (p.checked_sub(eras.capella_period)).context("a period before Capella")?;
        let mut summaries = vec![B256::ZERO; before as usize];
        summaries.push(root);
        Ok(Period { rec, summaries })
    }

    /// The whole proofs file of period record `rec`.
    async fn proofs(&self, rec: &PeriodRecord) -> Result<Vec<u8>> {
        let p = rec.period;
        let mut proofs = Vec::new();
        read_leaves(self.bee, rec.proofs_ref, MAX_PROOFS, 16, &mut |leaf| {
            proofs.extend(leaf);
            Ok(())
        })
        .await
        .with_context(|| format!("period {p}'s proofs file"))?;
        ensure!(
            proofs.len() as u64 == MAX_PROOFS,
            "period {p}'s proofs file has {} bytes",
            proofs.len()
        );
        Ok(proofs)
    }

    /// Honest block `n` of a closed period, verified through the source's own period record.
    async fn honest(&self, n: u64, period: &Period) -> Result<Honest> {
        let v = self
            .source
            .verify_closed(n, &period.summaries)
            .await
            .with_context(|| format!("the source's block {n}"))?;
        let body = self.source.body(&v).await?;
        let receipts = self.source.receipts(&v).await?;
        Ok(Honest { v, body, receipts })
    }

    /// The cases on single blocks, the control last: the end of `period`.
    async fn main(&self, period: u64, keys: &Keys<'_>) -> Result<Segment> {
        let key = keys.of("main")?;
        let p = self.period(period).await?;
        let mut proofs = self.proofs(&p.rec).await?;
        let mut placed = Vec::new();
        let mut n = p.rec.last_block;
        let lowest = (p.rec.first_block + 1).max(n.saturating_sub(SEARCH));
        for case in Case::MAIN.iter().rev() {
            // A block a case has no use for (an empty one) is copied as it is.
            let (h, forged) = loop {
                ensure!(
                    n >= lowest,
                    "no block near the end of period {period} fits case {}: take another \
                     --period",
                    case.id()
                );
                let h = self.honest(n, &p).await?;
                match cases::forge(*case, &h)? {
                    Some(f) => break (h, f),
                    None => {
                        self.record(&key, header_id(CHAIN, n), h.v.record.encode()?)
                            .await?
                    }
                }
                n -= 1;
            };
            self.put(&key, *case, &h, forged, &mut proofs).await?;
            placed.push(Placed {
                case: *case,
                block: n,
                said: String::new(),
            });
            n -= 1;
        }
        placed.reverse();
        let first = placed[0].block;
        ensure!(
            placed[0].case == Case::OutsidePeriod,
            "the block outside the period record must be the lowest"
        );
        let last = p.rec.last_block;
        let proofs_ref = self.file(proofs).await?;
        let rec = PeriodRecord {
            // Leaves the first block out: that is its case.
            first_block: first + 1,
            proofs_ref,
            ..p.rec.clone()
        };
        let hash = |h: Honest| h.v.hash;
        let ends = Ends {
            first: (first, hash(self.honest(first, &p).await?)),
            last: (last, hash(self.honest(last, &p).await?)),
        };
        self.frame(&key, &rec, ends).await?;
        let mut s = Segment {
            owner: key.address(),
            first,
            last,
            cases: placed,
        };
        self.check(&mut s, &p.summaries).await?;
        Ok(s)
    }

    /// A dataset of `period`'s last two blocks, both honest, for a case on the dataset itself.
    async fn small(&self, case: Case, period: u64, keys: &Keys<'_>) -> Result<Segment> {
        let key = keys.of(case.id())?;
        let p = self.period(period).await?;
        let last = p.rec.last_block;
        let first = last - 1;
        ensure!(first >= p.rec.first_block, "period {period} has one block");
        let mut hashes = Vec::new();
        for n in [first, last] {
            let h = self.honest(n, &p).await?;
            self.record(&key, header_id(CHAIN, n), h.v.record.encode()?)
                .await?;
            hashes.push(h.v.hash);
        }
        let bad = keccak256(case.id());
        let ends = Ends {
            first: (
                first,
                if case == Case::OriginHash {
                    bad
                } else {
                    hashes[0]
                },
            ),
            last: (
                last,
                if case == Case::EndHash {
                    bad
                } else {
                    hashes[1]
                },
            ),
        };
        self.frame(&key, &p.rec, ends).await?;
        let mut s = Segment {
            owner: key.address(),
            first,
            last,
            cases: vec![Placed {
                case,
                block: first,
                said: String::new(),
            }],
        };
        self.check(&mut s, &p.summaries).await?;
        Ok(s)
    }

    /// Uploads a case's block: its files, its header record, its change to the proofs.
    async fn put(
        &self,
        key: &PrivateKeySigner,
        case: Case,
        h: &Honest,
        f: Forged,
        proofs: &mut [u8],
    ) -> Result<()> {
        let mut rec: HeaderRecord = f.record;
        for (file, at) in [(f.body, &mut rec.body), (f.receipts, &mut rec.receipts)] {
            if let Some((data, codec)) = file {
                at.reference = self.file(data).await?;
                at.codec = codec;
            }
        }
        let slot = self.source.eras().slot_of(h.v.header.timestamp)?;
        cases::forge_entry(case, &mut proofs[entry_at(slot)]);
        if let Some(payload) = cases::payload(case, rec.encode()?) {
            self.record(key, header_id(CHAIN, h.v.header.number), payload)
                .await?;
        }
        Ok(())
    }

    /// The origin, period and end records, in the order the follower puts them.
    async fn frame(&self, key: &PrivateKeySigner, rec: &PeriodRecord, ends: Ends) -> Result<()> {
        let origin = OriginRecord {
            first_block: ends.first.0,
            first_block_hash: ends.first.1,
        };
        let end = EndRecord {
            last_block: ends.last.0,
            last_block_hash: ends.last.1,
            last_period: rec.period,
        };
        self.record(key, origin_id(CHAIN), origin.encode()?).await?;
        self.record(key, period_id(CHAIN, rec.period), rec.encode()?)
            .await?;
        self.record(key, end_id(CHAIN), end.encode()?).await
    }

    /// Reads every case back as the explorer does, and refuses one that does not end as it says.
    async fn check(&self, s: &mut Segment, summaries: &[B256]) -> Result<()> {
        let r = Reader::new(self.bee.clone(), s.owner, CHAIN)?;
        for p in &mut s.cases {
            let got = read_block(&r, p.block, summaries).await;
            p.said = match (p.case.expect(), got) {
                (Expect::Verifies, Ok(())) => "verifies".into(),
                (Expect::Refused(want), Err(e)) if format!("{e:#}").contains(want) => {
                    format!("{e:#}")
                }
                (Expect::Missing, Err(e)) if is_miss(&e) => "not there".into(),
                (want, got) => bail!(
                    "case {} at block {}: expected {want:?}, got {}",
                    p.case.id(),
                    p.block,
                    got.map_or_else(|e| format!("{e:#}"), |()| "a verified block".into())
                ),
            };
        }
        Ok(())
    }
}

/// The blocks and hashes the origin and end records name.
struct Ends {
    first: (u64, B256),
    last: (u64, B256),
}

/// Where `slot`'s entry is in its period's proofs file.
fn entry_at(slot: u64) -> std::ops::Range<usize> {
    let at = (slot % SLOTS_PER_PERIOD) as usize * ENTRY_SIZE;
    at..at + ENTRY_SIZE
}

fn is_404(e: &anyhow::Error) -> bool {
    format!("{e:#}").contains("failed: 404 Not Found")
}

/// A chunk the node does not have.
fn is_miss(e: &anyhow::Error) -> bool {
    is_404(e) || format!("{e:#}").contains("read chunk failed")
}

/// Block `n` as the explorer's block page reads it: the end record, the header, the body, and
/// the receipts, bounded by the body's count as the browser's module does.
async fn read_block(r: &Reader<Bee>, n: u64, summaries: &[B256]) -> Result<()> {
    let end = r.ended(summaries).await?;
    let trusted = r.trusted(end, true, summaries).await?;
    let v = r.verify(n, &trusted).await?;
    let body = r.body(&v).await?;
    let file = r.receipts_file(&v).await?;
    let rs = receipts::decode(&file, body.transactions.len())?;
    receipts::check(&v.header, &rs)
}
