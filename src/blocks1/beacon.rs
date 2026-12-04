//! Tying an execution block hash to the beacon chain (`docs/blocks1.md`, "Anchors" and
//! `PeriodRecord`): the chain's fork schedule, the slot of a header, the entries of a period
//! proofs file, and their Merkle branches.

use alloy::primitives::B256;
use anyhow::{Result, bail, ensure};
use sha2::{Digest, Sha256};

use super::layout::Anchor;

/// Slots per period: `SLOTS_PER_HISTORICAL_ROOT`, which is also a sync-committee period.
pub const SLOTS_PER_PERIOD: u64 = 8192;
/// Bytes per entry of a period proofs file; four entries per chunk, none across two.
pub const ENTRY_SIZE: usize = 1024;
/// `roots_branch` for `historical_summaries`: `block_roots` is a `Vector[Root, 8192]`.
pub(crate) const ROOTS_BRANCH_SUMMARIES: usize = 13;

/// Consensus forks with an execution payload, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Fork {
    Bellatrix,
    Capella,
    Deneb,
    Electra,
    Fulu,
    Gloas,
}

impl Fork {
    /// The name beacon nodes give it (`Eth-Consensus-Version`).
    pub fn name(self) -> &'static str {
        match self {
            Fork::Bellatrix => "bellatrix",
            Fork::Capella => "capella",
            Fork::Deneb => "deneb",
            Fork::Electra => "electra",
            Fork::Fulu => "fulu",
            Fork::Gloas => "gloas",
        }
    }

    /// Generalized index of the execution block hash in `BeaconBlock`: `body` is field 4 of
    /// five (index 12), then the path in the body (`docs/blocks1.md`, the table under
    /// "Historical summaries").
    pub fn execution_gindex(self) -> u64 {
        // In the body: Bellatrix and Capella `execution_payload` (9 of 16) `.block_hash` (12 of
        // 16); Deneb to Fulu the payload has 17 fields (32 leaves); Gloas
        // `signed_execution_payload_bid.message.parent_block_hash`, Myotis's
        // `EXECUTION_BLOCK_HASH_GINDEX_GLOAS`: the bid's parent, an earlier slot's payload,
        // not this slot's (`docs/blocks1.md`, "Gloas"). Refused until that rule is written.
        let in_body: u64 = match self {
            Fork::Bellatrix | Fork::Capella => 412,
            Fork::Deneb | Fork::Electra | Fork::Fulu => 812,
            Fork::Gloas => 2856,
        };
        let depth = depth(in_body);
        12 * (1 << depth) + (in_body - (1 << depth))
    }
}

/// The depth of a generalized index: the length of its branch.
fn depth(gindex: u64) -> u32 {
    63 - gindex.leading_zeros()
}

/// What blocks1 needs of a chain's consensus: its clock, eras and fork schedule, as a static
/// table, for a reader that has no beacon node. Not `lc1::source::ChainSpec`, which is read
/// from a beacon node; the follower checks this table against that one at start-up (part 4).
#[derive(Debug, Clone)]
pub struct BeaconEras {
    pub genesis_time: u64,
    pub seconds_per_slot: u64,
    /// The first block after the Merge.
    pub merge_block: u64,
    /// The first period of `historical_summaries` (Capella's, `len(historical_roots)`).
    pub capella_period: u64,
    /// Each fork's first slot, ascending.
    pub forks: Vec<(Fork, u64)>,
}

impl BeaconEras {
    /// Stops blocks1 before `slot`, the first slot of a fork it does not hash (Gloas, or any
    /// later fork a beacon node schedules): it then takes no block of the period that fork
    /// starts in, and ends at the boundary before it. Kept as a Gloas entry.
    pub fn stop_before(&mut self, slot: u64) {
        if self.fork_at(slot) < Some(Fork::Gloas) {
            self.forks.retain(|(_, s)| *s < slot);
            self.forks.push((Fork::Gloas, slot));
        }
    }

    pub fn mainnet() -> Self {
        let epoch = |e: u64| e * 32;
        Self {
            genesis_time: 1_606_824_023,
            seconds_per_slot: 12,
            merge_block: 15_537_394,
            capella_period: 758,
            forks: vec![
                (Fork::Bellatrix, epoch(144_896)),
                (Fork::Capella, epoch(194_048)),
                (Fork::Deneb, epoch(269_568)),
                (Fork::Electra, epoch(364_032)),
                (Fork::Fulu, epoch(411_392)),
            ],
        }
    }

    /// The spec of a chain blocks1 knows, by execution chain ID.
    pub fn for_chain(chain_id: u64) -> Result<Self> {
        match chain_id {
            1 => Ok(Self::mainnet()),
            _ => bail!("blocks1 does not know the beacon chain of chain {chain_id} yet"),
        }
    }

    /// The slot of a post-Merge header, from its timestamp.
    pub fn slot_of(&self, timestamp: u64) -> Result<u64> {
        ensure!(
            timestamp >= self.genesis_time,
            "timestamp {timestamp} before the beacon chain's genesis"
        );
        let since = timestamp - self.genesis_time;
        ensure!(
            since.is_multiple_of(self.seconds_per_slot),
            "timestamp {timestamp} is not on a slot boundary"
        );
        Ok(since / self.seconds_per_slot)
    }

    /// The fork at `slot`; `None` before Bellatrix (no execution payload).
    pub fn fork_at(&self, slot: u64) -> Option<Fork> {
        self.forks
            .iter()
            .rev()
            .find(|(_, start)| slot >= *start)
            .map(|(f, _)| *f)
    }

    /// The anchor a block must be verified against, from its number and timestamp.
    pub fn anchor_for(&self, number: u64, timestamp: u64) -> Result<Anchor> {
        if number < self.merge_block {
            return Ok(Anchor::Accumulator);
        }
        let period = self.slot_of(timestamp)? / SLOTS_PER_PERIOD;
        Ok(if period >= self.capella_period {
            Anchor::HistoricalSummaries
        } else {
            Anchor::HistoricalRoots
        })
    }
}

/// The lengths of an entry's two branches under `anchor` at `fork`. Gloas is refused until
/// blocks1 has a rule that a bid's payload was revealed (`docs/blocks1.md`, "Gloas").
fn branch_lengths(anchor: Anchor, fork: Fork) -> Result<(usize, usize)> {
    ensure!(
        fork != Fork::Gloas,
        "Gloas slots are not verified yet: a bid's block hash does not show that its payload \
         was revealed"
    );
    let roots = match anchor {
        Anchor::HistoricalSummaries => ROOTS_BRANCH_SUMMARIES,
        a => bail!("no period entries for anchor {a:?}"),
    };
    Ok((roots, depth(fork.execution_gindex()) as usize))
}

/// SHA-256 of two 32-byte nodes: one step of an SSZ Merkle tree.
pub(crate) fn sha256_pair(a: &B256, b: &B256) -> B256 {
    let mut h = Sha256::new();
    h.update(a);
    h.update(b);
    B256::from_slice(&h.finalize())
}

/// The root that `leaf` at generalized index `gindex` and its `branch` (siblings, bottom up)
/// hash to, or an error if the branch is not as long as the index is deep.
pub fn branch_root(leaf: &B256, branch: &[B256], gindex: u64) -> Result<B256> {
    ensure!(gindex > 0, "generalized index 0");
    ensure!(
        branch.len() == depth(gindex) as usize,
        "branch of {} for generalized index {gindex}",
        branch.len()
    );
    Ok(branch.iter().enumerate().fold(*leaf, |node, (i, sib)| {
        if (gindex >> i) & 1 == 1 {
            sha256_pair(sib, &node)
        } else {
            sha256_pair(&node, sib)
        }
    }))
}

/// One slot's entry of a period proofs file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub beacon_block_root: B256,
    /// From `beacon_block_root` to the period's root.
    pub roots_branch: Vec<B256>,
    /// From the execution block hash to `beacon_block_root`.
    pub execution_branch: Vec<B256>,
}

impl Entry {
    /// The entry's bytes, for a slot of `fork` under `anchor`: refused if a branch is not as
    /// long as they make it.
    pub fn encode(&self, anchor: Anchor, fork: Fork) -> Result<[u8; ENTRY_SIZE]> {
        let (roots, exec) = branch_lengths(anchor, fork)?;
        ensure!(
            self.roots_branch.len() == roots && self.execution_branch.len() == exec,
            "entry with branches of {} and {}, {fork:?} under {anchor:?} needs {roots} and {exec}",
            self.roots_branch.len(),
            self.execution_branch.len()
        );
        let mut out = [0u8; ENTRY_SIZE];
        let hashes = std::iter::once(&self.beacon_block_root)
            .chain(&self.roots_branch)
            .chain(&self.execution_branch);
        for (i, h) in hashes.enumerate() {
            out[32 * i..32 * (i + 1)].copy_from_slice(h.as_slice());
        }
        Ok(out)
    }

    /// The entry for a slot of `fork` under `anchor`; `None` for an all-zero entry (no block
    /// the dataset holds).
    pub fn decode(buf: &[u8], anchor: Anchor, fork: Fork) -> Result<Option<Self>> {
        ensure!(buf.len() == ENTRY_SIZE, "entry of {} bytes", buf.len());
        if buf.iter().all(|&b| b == 0) {
            return Ok(None);
        }
        let (roots, exec) = branch_lengths(anchor, fork)?;
        let used = 32 * (1 + roots + exec);
        ensure!(
            buf[used..].iter().all(|&b| b == 0),
            "entry padding is not zero"
        );
        let hash = |i: usize| B256::from_slice(&buf[32 * i..32 * (i + 1)]);
        Ok(Some(Self {
            beacon_block_root: hash(0),
            roots_branch: (1..=roots).map(hash).collect(),
            execution_branch: (1 + roots..1 + roots + exec).map(hash).collect(),
        }))
    }

    /// Checks that `block_hash` is the execution block of `slot` under `block_summary_root`,
    /// `historical_summaries[period − capella_period].block_summary_root`.
    pub fn verify_summaries(
        &self,
        block_hash: &B256,
        slot: u64,
        fork: Fork,
        block_summary_root: &B256,
    ) -> Result<()> {
        branch_lengths(Anchor::HistoricalSummaries, fork)?;
        let beacon = branch_root(block_hash, &self.execution_branch, fork.execution_gindex())?;
        ensure!(
            beacon == self.beacon_block_root,
            "the execution branch leads to {beacon}, not to beacon block {}",
            self.beacon_block_root
        );
        let root = branch_root(
            &self.beacon_block_root,
            &self.roots_branch,
            SLOTS_PER_PERIOD + slot % SLOTS_PER_PERIOD,
        )?;
        ensure!(
            root == *block_summary_root,
            "beacon block {} of slot {slot} leads to {root}, not to the period's block summary \
             root {block_summary_root}",
            self.beacon_block_root
        );
        Ok(())
    }
}

/// The Merkle tree of a `Vector[Root, N]` (`N` a power of two): the period's
/// `block_summary_root`, and each entry's `roots_branch`, built once for all of them.
pub struct VectorTree {
    /// Level 0 the elements, the last level the root.
    levels: Vec<Vec<B256>>,
}

impl VectorTree {
    pub fn new(roots: &[B256]) -> Self {
        assert!(roots.len().is_power_of_two());
        let mut levels = vec![roots.to_vec()];
        while levels.last().unwrap().len() > 1 {
            let next = levels
                .last()
                .unwrap()
                .chunks(2)
                .map(|p| sha256_pair(&p[0], &p[1]))
                .collect();
            levels.push(next);
        }
        Self { levels }
    }

    pub fn root(&self) -> B256 {
        self.levels.last().unwrap()[0]
    }

    /// The siblings of element `index`, bottom up.
    pub fn branch(&self, index: usize) -> Vec<B256> {
        assert!(
            index < self.levels[0].len(),
            "element {index} of a vector of {}",
            self.levels[0].len()
        );
        let mut i = index;
        self.levels[..self.levels.len() - 1]
            .iter()
            .map(|level| {
                let sibling = level[i ^ 1];
                i /= 2;
                sibling
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy::primitives::keccak256;

    #[test]
    fn generalized_index_zero_is_an_error() {
        assert!(branch_root(&B256::ZERO, &[], 0).is_err());
        assert!(branch_root(&B256::ZERO, &[], 1).is_ok());
    }

    #[test]
    fn execution_gindices() {
        // Relative to the body: Myotis's constants for Deneb (812) and Gloas (2856).
        assert_eq!(Fork::Capella.execution_gindex(), 3228);
        assert_eq!(Fork::Bellatrix.execution_gindex(), 3228);
        assert_eq!(Fork::Deneb.execution_gindex(), 6444);
        assert_eq!(Fork::Fulu.execution_gindex(), 6444);
        assert_eq!(Fork::Gloas.execution_gindex(), 25_384);
        let len = |f: Fork| depth(f.execution_gindex());
        assert_eq!(
            [len(Fork::Capella), len(Fork::Deneb), len(Fork::Gloas)],
            [11, 12, 14]
        );
        // The largest entry fits: the root, 13 roots and 14 execution siblings.
        const { assert!(32 * (1 + 13 + 14) <= ENTRY_SIZE) };
    }

    #[test]
    fn mainnet_clock_and_eras() {
        let m = BeaconEras::mainnet();
        // Block 15,537,394, the first after the Merge, at slot 4,700,013.
        assert_eq!(m.slot_of(1_663_224_179).unwrap(), 4_700_013);
        assert!(m.slot_of(1_663_224_180).is_err());
        assert_eq!(m.fork_at(4_700_013), Some(Fork::Bellatrix));
        assert_eq!(m.fork_at(6_209_536), Some(Fork::Capella));
        assert_eq!(m.fork_at(6_209_535), Some(Fork::Bellatrix));
        assert_eq!(m.fork_at(0), None);
        assert_eq!(m.anchor_for(15_537_393, 0).unwrap(), Anchor::Accumulator);
        assert_eq!(
            m.anchor_for(15_537_394, 1_663_224_179).unwrap(),
            Anchor::HistoricalRoots
        );
        // A post-Merge block needs a timestamp on a slot.
        assert!(m.anchor_for(15_537_394, 1_663_224_180).is_err());
        assert_eq!(
            m.anchor_for(17_034_870, m.genesis_time + 12 * 6_209_536)
                .unwrap(),
            Anchor::HistoricalSummaries
        );
        assert_eq!(6_209_536 / SLOTS_PER_PERIOD, m.capella_period);
        assert!(BeaconEras::for_chain(100).is_err());
    }

    /// A period with made-up roots, and an execution block hash tied to the beacon block of
    /// `slot` by a made-up branch.
    fn period(slot: u64, fork: Fork) -> (B256, Entry, B256) {
        let block_hash = keccak256(b"execution block");
        let exec_len = depth(fork.execution_gindex()) as usize;
        let execution_branch: Vec<_> = (0..exec_len as u64)
            .map(|i| keccak256(i.to_be_bytes()))
            .collect();
        let beacon_block_root =
            branch_root(&block_hash, &execution_branch, fork.execution_gindex()).unwrap();
        let mut roots: Vec<_> = (0..SLOTS_PER_PERIOD)
            .map(|i| keccak256((i + 1_000_000).to_be_bytes()))
            .collect();
        let i = (slot % SLOTS_PER_PERIOD) as usize;
        roots[i] = beacon_block_root;
        let tree = VectorTree::new(&roots);
        let (summary_root, roots_branch) = (tree.root(), tree.branch(i));
        let entry = Entry {
            beacon_block_root,
            roots_branch,
            execution_branch,
        };
        (block_hash, entry, summary_root)
    }

    #[test]
    fn an_entry_verifies_and_roundtrips() {
        for (slot, fork) in [
            (6_209_536 + 77, Fork::Capella),
            (13_164_544 + 8191, Fork::Fulu),
        ] {
            let (hash, entry, root) = period(slot, fork);
            let bytes = entry.encode(Anchor::HistoricalSummaries, fork).unwrap();
            let decoded = Entry::decode(&bytes, Anchor::HistoricalSummaries, fork)
                .unwrap()
                .unwrap();
            assert_eq!(decoded, entry);
            decoded.verify_summaries(&hash, slot, fork, &root).unwrap();
            // Another block, another slot of the period, another period root: refused.
            assert!(
                decoded
                    .verify_summaries(&keccak256(b"other"), slot, fork, &root)
                    .is_err()
            );
            assert!(
                decoded
                    .verify_summaries(&hash, slot - 1, fork, &root)
                    .is_err()
            );
            assert!(
                decoded
                    .verify_summaries(&hash, slot, fork, &keccak256(b"root"))
                    .is_err()
            );
        }
    }

    #[test]
    fn entries_are_strict() {
        let none = Entry::decode(&[0; ENTRY_SIZE], Anchor::HistoricalSummaries, Fork::Deneb);
        assert_eq!(none.unwrap(), None);
        let (_, entry, _) = period(8_626_176, Fork::Deneb);
        let mut bytes = entry
            .encode(Anchor::HistoricalSummaries, Fork::Deneb)
            .unwrap();
        bytes[ENTRY_SIZE - 1] = 1;
        assert!(Entry::decode(&bytes, Anchor::HistoricalSummaries, Fork::Deneb).is_err());
        // Read as a fork with a shorter branch, the last sibling is in the padding.
        // Encoded for the wrong fork: refused.
        assert!(
            entry
                .encode(Anchor::HistoricalSummaries, Fork::Capella)
                .is_err()
        );
        let bytes = entry
            .encode(Anchor::HistoricalSummaries, Fork::Deneb)
            .unwrap();
        assert!(Entry::decode(&bytes, Anchor::HistoricalSummaries, Fork::Capella).is_err());
        assert!(Entry::decode(&bytes, Anchor::HistoricalRoots, Fork::Deneb).is_err());
    }

    #[test]
    fn gloas_is_refused_until_it_has_a_rule() {
        let (hash, entry, root) = period(8_626_176, Fork::Deneb);
        let e = Entry::decode(&[1; ENTRY_SIZE], Anchor::HistoricalSummaries, Fork::Gloas);
        assert!(format!("{:#}", e.unwrap_err()).contains("Gloas"));
        assert!(
            entry
                .encode(Anchor::HistoricalSummaries, Fork::Gloas)
                .is_err()
        );
        assert!(
            entry
                .verify_summaries(&hash, 8_626_176, Fork::Gloas, &root)
                .is_err()
        );
    }
}
