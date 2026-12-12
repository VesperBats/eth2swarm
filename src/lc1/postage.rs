//! The storage proofs behind lc1's postage records ([docs/lc1-postage.md](../../docs/lc1-postage.md)).
//!
//! An Erigon 3 node without commitment history proves only its newest block: `eth_getProof`
//! at any older one fails ("witness root does not match header root"). A postage record
//! needs the proof of a *finalized* block, a few minutes old by the time a finality update
//! names it. So [`HeadProofs`] asks for the proof of every new head as it comes, keeps those
//! of the last [`KEEP`] blocks by block hash, and the publisher takes the one of the block
//! finality reaches. A head it missed (the node advanced between two calls) only means
//! that block cannot be a record's; the next interval's finalized block will be another.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use alloy::primitives::{Address, B256, keccak256};
use alloy::providers::Provider;
use anyhow::{Context, Result, ensure};
use tracing::{debug, info, warn};

use ethswarm_verify::lc1::postage::{StorageProof, stamp};

use super::list::Snapshot;

/// Head proofs kept: Gnosis Chain finalizes some 3 epochs (48 blocks, 4 minutes) behind
/// the head; 256 blocks are 21 minutes.
pub const KEEP: usize = 256;

/// How often the node is asked for its head.
const POLL: Duration = Duration::from_secs(2);

/// One head's proof, as `eth_getProof` gave it, with the block's header.
#[derive(Debug, Clone)]
pub struct HeadProof {
    pub number: u64,
    pub hash: B256,
    pub header: Vec<u8>,
    pub account_proof: Vec<Vec<u8>>,
    pub storage_proofs: Vec<(B256, Vec<Vec<u8>>)>,
    /// The batches proven, and the list they came from (`--lc1-postage-list`), as they
    /// were when this head was asked for.
    pub batches: Arc<Snapshot>,
}

impl HeadProof {
    /// The record object, with the finality update that finalizes this block.
    pub fn object(&self, contract: Address, finality_update: &[u8]) -> Result<StorageProof> {
        StorageProof::build(
            finality_update.to_vec(),
            self.header.clone(),
            contract,
            &self.account_proof,
            &self.storage_proofs,
        )
    }
}

/// The proofs of the last [`KEEP`] heads, filled by a task of its own.
#[derive(Clone)]
pub struct HeadProofs {
    kept: Arc<Mutex<VecDeque<HeadProof>>>,
    pub contract: Address,
    /// The batches the next heads are proven for ([`Self::set_batches`]).
    batches: Arc<Mutex<Arc<Snapshot>>>,
    /// Shared by the clones: the last one dropped stops the task.
    task: Arc<AbortOnDrop>,
}

/// The polling task, stopped when this is dropped.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl HeadProofs {
    /// Starts asking `provider` for the proof of PostageStamp's slots of `batches` at every
    /// new head. Checks once, before it returns, that the node answers.
    pub async fn start<P: Provider + Clone + 'static>(
        provider: P,
        contract: Address,
        batches: Arc<Snapshot>,
    ) -> Result<Self> {
        let first = head_proof(&provider, contract, batches.clone())
            .await
            .context("the postage proofs need eth_getProof and debug_getRawHeader of --rpc")?;
        info!(
            "lc1 postage: proving {} slots of {contract} at every head, from block {}",
            first.storage_proofs.len(),
            first.number
        );
        let kept = Arc::new(Mutex::new(VecDeque::from([first])));
        let batches = Arc::new(Mutex::new(batches));
        let task = tokio::spawn(poll(provider, contract, batches.clone(), kept.clone()));
        Ok(HeadProofs {
            kept,
            contract,
            batches,
            task: Arc::new(AbortOnDrop(task)),
        })
    }

    /// Proves `batches` from the next head on; the heads kept keep the batches they were
    /// proven for.
    pub fn set_batches(&self, batches: Arc<Snapshot>) {
        *self.batches.lock().unwrap() = batches;
    }

    /// The batches the next heads are proven for.
    pub fn batches(&self) -> Arc<Snapshot> {
        self.batches.lock().unwrap().clone()
    }

    /// The kept proof of the block `hash`.
    pub fn get(&self, hash: &B256) -> Option<HeadProof> {
        let kept = self.kept.lock().unwrap();
        kept.iter().find(|p| p.hash == *hash).cloned()
    }

    /// Whether the polling task still runs (it ends only by a panic).
    pub fn running(&self) -> bool {
        !self.task.0.is_finished()
    }

    /// The oldest and newest block kept, for logs.
    pub fn range(&self) -> Option<(u64, u64)> {
        let kept = self.kept.lock().unwrap();
        Some((kept.front()?.number, kept.back()?.number))
    }
}

async fn poll<P: Provider>(
    provider: P,
    contract: Address,
    batches: Arc<Mutex<Arc<Snapshot>>>,
    kept: Arc<Mutex<VecDeque<HeadProof>>>,
) {
    let mut failures = 0u32;
    loop {
        tokio::time::sleep(POLL).await;
        let last = kept.lock().unwrap().back().map(|p| p.number);
        match provider.get_block_number().await {
            Ok(n) if Some(n) == last => continue,
            Ok(_) => {}
            Err(e) => {
                debug!("lc1 postage: no head: {e}");
                continue;
            }
        }
        let now = batches.lock().unwrap().clone();
        match head_proof(&provider, contract, now).await {
            Ok(p) => {
                failures = 0;
                let mut kept = kept.lock().unwrap();
                if kept.back().is_some_and(|b| b.number >= p.number) {
                    continue;
                }
                kept.push_back(p);
                while kept.len() > KEEP {
                    kept.pop_front();
                }
            }
            // The head moved between the calls, or the node is busy: the next poll tries
            // again. Logged loudly only when it keeps failing.
            Err(e) => {
                failures += 1;
                if failures.is_multiple_of(30) {
                    warn!("lc1 postage: {failures} head proofs failed in a row, the last: {e:#}");
                } else {
                    debug!("lc1 postage: head proof failed: {e:#}");
                }
            }
        }
    }
}

/// The proof of the slots of `batches` at the node's head, checked: the header is the
/// head's, and the proofs reach its state root.
async fn head_proof<P: Provider>(
    provider: &P,
    contract: Address,
    batches: Arc<Snapshot>,
) -> Result<HeadProof> {
    let slots = &stamp::slots(&batches.proven);
    let number = provider.get_block_number().await?;
    let proof = provider
        .get_proof(contract, slots.to_vec())
        .number(number)
        .await
        .with_context(|| format!("eth_getProof at block {number}"))?;
    let header: alloy::primitives::Bytes = provider
        .raw_request(
            "debug_getRawHeader".into(),
            (alloy::primitives::U64::from(number),),
        )
        .await
        .with_context(|| format!("debug_getRawHeader of block {number}"))?;
    let header = header.to_vec();
    let hash = keccak256(&header);
    ensure!(
        proof.storage_proof.len() == slots.len(),
        "{} storage proofs for {} slots",
        proof.storage_proof.len(),
        slots.len()
    );
    let storage_proofs = proof
        .storage_proof
        .iter()
        .zip(slots)
        .map(|(s, slot)| {
            ensure!(
                B256::from(s.key.as_b256()) == *slot,
                "a storage proof for another slot"
            );
            Ok((*slot, s.proof.iter().map(|n| n.to_vec()).collect()))
        })
        .collect::<Result<Vec<_>>>()?;
    let p = HeadProof {
        number,
        hash,
        header,
        account_proof: proof.account_proof.iter().map(|n| n.to_vec()).collect(),
        storage_proofs,
        batches,
    };
    // A proof that does not reach the header's state root is the "witness" race of a head
    // that moved under the call: refused here, asked again at the next head.
    let checked = p.object(contract, &[0])?.check(hash)?;
    ensure!(
        checked.block_number == number,
        "header of block {}, asked for {number}",
        checked.block_number
    );
    Ok(p)
}
