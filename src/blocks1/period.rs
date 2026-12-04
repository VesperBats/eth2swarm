//! Building a closed period's proof entries from a beacon node (`docs/blocks1.md`,
//! "Publishing", step 6).
//!
//! The beacon blocks are untrusted input and are checked before anything is built from them:
//! the period's block roots, rebuilt from the blocks, must hash to the period's
//! `block_summary_root` (from `historical_summaries`, which the caller verified), and every
//! block the dataset holds must be the execution block its beacon block names.

use std::collections::BTreeMap;
use std::future::Future;

use alloy::primitives::B256;
use alloy::transports::http::reqwest::{self, StatusCode, Url};
use anyhow::{Context, Result, ensure};
use futures::{StreamExt, TryStreamExt, stream};

use super::beacon::{BeaconEras, Entry, SLOTS_PER_PERIOD, VectorTree};
use super::ssz::{HashedBlock, hash_signed_block};

/// How far back before a period a beacon block is looked for, when the period's first slots
/// are missed.
const LOOK_BACK: u64 = 64;

/// The beacon blocks of a chain, by slot.
pub trait BeaconSource {
    /// The block of `slot`, hashed; `None` for a missed slot.
    fn block(&self, slot: u64) -> impl Future<Output = Result<Option<HashedBlock>>> + Send;
}

/// A beacon node's REST API (`/eth/v2/beacon/blocks/<slot>`, SSZ).
pub struct BeaconBlocks {
    base: Url,
    http: reqwest::Client,
    spec: BeaconEras,
}

impl BeaconBlocks {
    pub fn new(mut base: Url, spec: BeaconEras) -> Result<Self> {
        // `join` keeps no query: a key passed in one would be lost on every request.
        ensure!(
            base.query().is_none(),
            "a beacon node URL with a query ({base}): pass the key another way"
        );
        // `join` replaces the last path segment of a base without a trailing slash.
        if !base.path().ends_with('/') {
            base.set_path(&format!("{}/", base.path()));
        }
        Ok(Self {
            base,
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(60))
                .build()?,
            spec,
        })
    }

    async fn fetch(&self, slot: u64) -> Result<Option<HashedBlock>> {
        let url = self.base.join(&format!("eth/v2/beacon/blocks/{slot}"))?;
        let resp = self
            .http
            .get(url)
            .header("Accept", "application/octet-stream")
            .send()
            .await?;
        if resp.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let resp = resp.error_for_status()?;
        let fork = self
            .spec
            .fork_at(slot)
            .with_context(|| format!("slot {slot} before Bellatrix"))?;
        let header = |name: &str| {
            resp.headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_ascii_lowercase()
        };
        let (kind, version) = (header("content-type"), header("eth-consensus-version"));
        ensure!(
            kind.starts_with("application/octet-stream"),
            "the node answered {kind:?}, not SSZ"
        );
        ensure!(
            version == fork.name(),
            "the node says slot {slot} is {version:?}, this build has it in {}",
            fork.name()
        );
        let ssz = resp.bytes().await?;
        let h = hash_signed_block(fork, &ssz)?;
        ensure!(
            h.slot == slot,
            "asked for slot {slot}, got a block of slot {}",
            h.slot
        );
        Ok(Some(h))
    }
}

/// Tries for each beacon block before a period is given up.
const ATTEMPTS: u32 = 6;

impl BeaconSource for BeaconBlocks {
    async fn block(&self, slot: u64) -> Result<Option<HashedBlock>> {
        let mut wait = std::time::Duration::from_secs(2);
        for attempt in 1.. {
            match self.fetch(slot).await {
                Ok(b) => return Ok(b),
                Err(e) if attempt < ATTEMPTS && transient(&e) => {
                    tracing::warn!("beacon block {slot}, attempt {attempt}/{ATTEMPTS}: {e:#}");
                    tokio::time::sleep(wait).await;
                    wait *= 2;
                }
                Err(e) => return Err(e.context(format!("beacon block {slot}"))),
            }
        }
        unreachable!()
    }
}

/// Whether a failed fetch may succeed when tried again: a transport error, a timeout, or a
/// 5xx or 429 answer. A block that fails a check (its fork, content type, slot or SSZ) fails
/// the same way every time.
fn transient(e: &anyhow::Error) -> bool {
    e.downcast_ref::<reqwest::Error>().is_some_and(|e| {
        e.status()
            .is_none_or(|s| s.is_server_error() || s == StatusCode::TOO_MANY_REQUESTS)
    })
}

/// Beacon blocks fetched at once while a period is built.
const CONCURRENCY: usize = 16;

/// The entries of period `period`, one per slot, for the blocks the dataset holds (`held`:
/// number → hash, every block of the dataset in the period, all after the Merge), and the
/// first and last of them. Only for a period from Capella on, whose `block_summary_root` is in
/// `historical_summaries`: the entries verify under that anchor only.
pub async fn build(
    src: &impl BeaconSource,
    eras: &BeaconEras,
    period: u64,
    block_summary_root: &B256,
    held: &BTreeMap<u64, B256>,
) -> Result<(Vec<Option<Entry>>, (u64, u64))> {
    ensure!(
        !held.is_empty(),
        "period {period}: no block of the dataset in it"
    );
    ensure!(
        period >= eras.capella_period,
        "period {period} is before Capella (period {}): no historical summary holds it",
        eras.capella_period
    );
    let first_slot = period * SLOTS_PER_PERIOD;
    let fetched: Vec<Option<HashedBlock>> = stream::iter(first_slot..first_slot + SLOTS_PER_PERIOD)
        .map(|slot| src.block(slot))
        .buffered(CONCURRENCY)
        .try_collect()
        .await?;
    let mut roots = Vec::with_capacity(SLOTS_PER_PERIOD as usize);
    let mut blocks: Vec<Option<HashedBlock>> = Vec::with_capacity(SLOTS_PER_PERIOD as usize);
    // `block_roots[i]` is the root of the newest block at or before slot `first_slot + i`: a
    // missed first slot repeats the newest block before the period, looked for only then.
    let mut newest = None;
    for b in fetched {
        match &b {
            Some(b) => newest = Some(b.root),
            None if newest.is_none() => {
                for back in 1..=LOOK_BACK.min(first_slot) {
                    if let Some(b) = src.block(first_slot - back).await? {
                        newest = Some(b.root);
                        break;
                    }
                }
            }
            None => {}
        }
        roots.push(newest.with_context(|| {
            format!("no beacon block in the {LOOK_BACK} slots before period {period}")
        })?);
        blocks.push(b);
    }
    ensure!(
        blocks.iter().any(Option::is_some),
        "period {period}: the beacon node has no block of it (pruned, not backfilled, or a \
         wrong URL?)"
    );
    let tree = VectorTree::new(&roots);
    ensure!(
        tree.root() == *block_summary_root,
        "period {period}: the beacon node's blocks give block roots {}, historical_summaries \
         says {block_summary_root} (a node missing some of the period's blocks answers them as \
         missed slots)",
        tree.root()
    );

    let mut entries = vec![None; SLOTS_PER_PERIOD as usize];
    let mut found = BTreeMap::new();
    for (i, b) in blocks.iter().enumerate() {
        // A block before the Merge has an empty payload.
        let Some(b) = b.as_ref().filter(|b| !b.execution_block_hash.is_zero()) else {
            continue;
        };
        let Some(hash) = held.get(&b.execution_block_number) else {
            continue;
        };
        ensure!(
            *hash == b.execution_block_hash,
            "period {period}: block {} is {hash} in the dataset, the beacon block of slot {} \
             names {}",
            b.execution_block_number,
            b.slot,
            b.execution_block_hash
        );
        found.insert(b.execution_block_number, i);
        entries[i] = Some(Entry {
            beacon_block_root: b.root,
            roots_branch: tree.branch(i),
            execution_branch: b.execution_branch.clone(),
        });
    }
    ensure!(
        found.len() == held.len(),
        "period {period}: {} of the dataset's {} blocks have no beacon block",
        held.len() - found.len(),
        held.len()
    );
    let first = *held.keys().next().context("a period without blocks")?;
    let last = *held.keys().next_back().unwrap();
    Ok((entries, (first, last)))
}

#[cfg(test)]
mod tests {
    use super::super::beacon::{Fork, branch_root};
    use super::*;
    use alloy::primitives::keccak256;

    /// Made-up beacon blocks: one per slot except the missed ones, each tied to its execution
    /// block by a made-up branch.
    struct Fake {
        blocks: BTreeMap<u64, HashedBlock>,
    }

    impl BeaconSource for Fake {
        async fn block(&self, slot: u64) -> Result<Option<HashedBlock>> {
            Ok(self.blocks.get(&slot).cloned())
        }
    }

    const PERIOD: u64 = 1_700;

    fn fake(missed: &[u64]) -> (Fake, BTreeMap<u64, B256>) {
        let first = PERIOD * SLOTS_PER_PERIOD;
        let branch: Vec<B256> = (0..12u64).map(|i| keccak256(i.to_be_bytes())).collect();
        let mut blocks = BTreeMap::new();
        let mut held = BTreeMap::new();
        let mut number: u64 = 24_000_000;
        for slot in first - 3..first + SLOTS_PER_PERIOD {
            if missed.contains(&slot) {
                continue;
            }
            let hash = keccak256(number.to_be_bytes());
            let root = branch_root(&hash, &branch, Fork::Fulu.execution_gindex()).unwrap();
            blocks.insert(
                slot,
                HashedBlock {
                    slot,
                    root,
                    execution_block_number: number,
                    execution_block_hash: hash,
                    execution_branch: branch.clone(),
                },
            );
            if slot >= first {
                held.insert(number, hash);
            }
            number += 1;
        }
        (Fake { blocks }, held)
    }

    /// The period's `block_summary_root` from the fake chain.
    fn summary(f: &Fake) -> B256 {
        let first = PERIOD * SLOTS_PER_PERIOD;
        let mut newest = f.blocks[&(first - 1)].root;
        let roots: Vec<B256> = (first..first + SLOTS_PER_PERIOD)
            .map(|s| {
                if let Some(b) = f.blocks.get(&s) {
                    newest = b.root;
                }
                newest
            })
            .collect();
        VectorTree::new(&roots).root()
    }

    #[tokio::test]
    async fn entries_for_the_blocks_held() {
        let first = PERIOD * SLOTS_PER_PERIOD;
        // The period's first slot and one later are missed.
        let (f, held) = fake(&[first, first + 10]);
        let root = summary(&f);
        let (entries, (lo, hi)) = build(&f, &BeaconEras::mainnet(), PERIOD, &root, &held)
            .await
            .unwrap();
        assert_eq!(
            (lo, hi),
            (*held.keys().next().unwrap(), *held.keys().last().unwrap())
        );
        assert!(entries[0].is_none() && entries[10].is_none());
        let e = entries[11].as_ref().unwrap();
        // Slot 11 holds the period's tenth block: slots 0 and 10 are missed.
        let (_, h) = held.iter().nth(9).unwrap();
        e.verify_summaries(h, first + 11, Fork::Fulu, &root)
            .unwrap();
        assert_eq!(entries.iter().flatten().count(), held.len());
    }

    #[tokio::test]
    async fn the_beacon_node_is_checked() {
        let (f, held) = fake(&[]);
        let root = summary(&f);
        // A period before Capella has no historical summary.
        let e = build(&f, &BeaconEras::mainnet(), 757, &root, &held)
            .await
            .unwrap_err();
        assert!(e.to_string().contains("before Capella"), "{e}");
        // Another summary root: the node's blocks are not that period's.
        let e = build(&f, &BeaconEras::mainnet(), PERIOD, &B256::ZERO, &held)
            .await
            .unwrap_err();
        assert!(e.to_string().contains("historical_summaries"), "{e}");
        // A dataset block the beacon chain does not name.
        let mut other = held.clone();
        *other.values_mut().nth(5).unwrap() = B256::repeat_byte(1);
        let e = build(&f, &BeaconEras::mainnet(), PERIOD, &root, &other)
            .await
            .unwrap_err();
        assert!(e.to_string().contains("names"), "{e}");
        // A dataset block that is in no beacon block of the period.
        let mut extra = held.clone();
        extra.insert(1, B256::ZERO);
        let e = build(&f, &BeaconEras::mainnet(), PERIOD, &root, &extra)
            .await
            .unwrap_err();
        assert!(e.to_string().contains("no beacon block"), "{e}");
    }

    /// Against a real beacon node: `ETH2SWARM_BEACON=<url> cargo test -- --ignored
    /// beacon_api`: one Fulu block, hashed to its root.
    #[tokio::test]
    #[ignore]
    async fn beacon_api() {
        let url = std::env::var("ETH2SWARM_BEACON")
            .unwrap_or_else(|_| "https://lodestar-mainnet.chainsafe.io/".into());
        let api = BeaconBlocks::new(url.parse().unwrap(), BeaconEras::mainnet()).unwrap();
        let b = api.block(13_164_600).await.unwrap().unwrap();
        assert_eq!(
            b.root,
            "0x6dcba51812e7d8acfb494c02956a50be57411a37dc99f67342e02461f849e23c"
                .parse::<B256>()
                .unwrap()
        );
        assert!(b.execution_block_number > 23_000_000);
    }
}
