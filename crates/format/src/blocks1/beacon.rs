//! Tying an execution block hash to the beacon chain (`docs/blocks1.md`, "Anchors" and
//! `PeriodRecord`): the chain's fork schedule, the slot of a header, the entries of a period
//! proofs file, and their Merkle branches.

use alloy_primitives::B256;
use anyhow::{Result, bail, ensure};
use sha2::{Digest, Sha256};

use super::layout::Anchor;

/// Slots per period: `SLOTS_PER_HISTORICAL_ROOT`, which is also a sync-committee period.
pub const SLOTS_PER_PERIOD: u64 = 8192;
/// Bytes per entry of a period proofs file; four entries per chunk, none across two.
pub const ENTRY_SIZE: usize = 1024;
/// `roots_branch` for `historical_summaries`: `block_roots` is a `Vector[Root, 8192]`.
pub const ROOTS_BRANCH_SUMMARIES: usize = 13;

/// Consensus forks with an execution payload, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Fork {
    Bellatrix,
    Capella,
    Deneb,
    Electra,
    Fulu,
    /// ePBS: a beacon block carries a builder's bid, not a payload. Its entry proves the
    /// bid's `parent_block_hash`, the execution block before the slot's own
    /// (`docs/blocks1.md`, "Gloas").
    Gloas,
    /// A fork after Gloas that a beacon node schedules and this build has no layout for
    /// ([`BeaconEras::stop_before`]): nothing of it is hashed or verified.
    Later,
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
            Fork::Later => "a fork after gloas",
        }
    }

    /// Generalized index of the execution block hash an entry proves in `BeaconBlock`: `body`
    /// is field 4 of five (index 12), then the path in the body (`docs/blocks1.md`, the table
    /// under "Historical summaries"). Up to Fulu it is the hash of the slot's own payload; in
    /// Gloas the hash of the execution block **before** it ([`BeaconEras::proves_parent`]).
    pub fn execution_gindex(self) -> u64 {
        // In the body: Bellatrix and Capella `execution_payload` (9 of 16) `.block_hash` (12 of
        // 16); Deneb to Fulu the payload has 17 fields (32 leaves); Gloas
        // `signed_execution_payload_bid.message.parent_block_hash`, the consensus specs'
        // `EXECUTION_BLOCK_HASH_GINDEX_GLOAS` (and Myotis's): the body is a progressive
        // container of 13 fields (the bid is field 10: the active-fields mix-in, past the
        // subtrees of 1 and 4, leaf 5 of the subtree of 16), `message` is field 0 of two, and
        // `parent_block_hash` field 0 of the bid, a progressive container too. `Later` has no
        // layout: [`branch_lengths`] refuses it before this index is used.
        let in_body: u64 = match self {
            Fork::Bellatrix | Fork::Capella => 412,
            Fork::Deneb | Fork::Electra | Fork::Fulu => 812,
            Fork::Gloas | Fork::Later => 2856,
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
    /// Stops blocks1 before `slot`, the first slot of a fork it does not hash (any fork after
    /// Gloas that a beacon node schedules): it then takes no block of the period that fork
    /// starts in, and ends at the boundary before it. Kept as a [`Fork::Later`] entry.
    pub fn stop_before(&mut self, slot: u64) {
        if self.fork_at(slot) < Some(Fork::Later) {
            self.forks.retain(|(_, s)| *s < slot);
            self.forks.push((Fork::Later, slot));
        }
    }

    /// Whether the execution block of `slot` is proven by the entry of the **next** execution
    /// block's slot instead of its own: from Gloas on, where a beacon block commits to a bid
    /// whose payload may never be revealed, and only the next bid's `parent_block_hash` shows
    /// that it became part of the chain (`docs/blocks1.md`, "Gloas").
    pub fn proves_parent(&self, slot: u64) -> bool {
        self.fork_at(slot) >= Some(Fork::Gloas)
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
                // 2027-01-26 14:40:23 UTC, the first slot of period 1,975 (consensus-specs
                // v1.7.3, `configs/mainnet.yaml`).
                (Fork::Gloas, epoch(505_600)),
            ],
        }
    }

    /// Sepolia, which blocks1 is tested against: in Gloas since epoch 353,024 (2026-10-06),
    /// the first slot of period 1,379.
    pub fn sepolia() -> Self {
        let epoch = |e: u64| e * 32;
        Self {
            genesis_time: 1_655_733_600,
            seconds_per_slot: 12,
            merge_block: 1_450_409,
            capella_period: 222,
            forks: vec![
                (Fork::Bellatrix, epoch(100)),
                (Fork::Capella, epoch(56_832)),
                (Fork::Deneb, epoch(132_608)),
                (Fork::Electra, epoch(222_464)),
                (Fork::Fulu, epoch(272_640)),
                (Fork::Gloas, epoch(353_024)),
            ],
        }
    }

    /// The spec of a chain blocks1 knows, by execution chain ID.
    pub fn for_chain(chain_id: u64) -> Result<Self> {
        match chain_id {
            1 => Ok(Self::mainnet()),
            11_155_111 => Ok(Self::sepolia()),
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

/// The lengths of an entry's two branches under `anchor` at `fork`. A fork after Gloas is
/// refused: this build has no layout for it.
fn branch_lengths(anchor: Anchor, fork: Fork) -> Result<(usize, usize)> {
    ensure!(
        fork != Fork::Later,
        "slots of a fork after Gloas are not verified: this build does not know its beacon \
         block layout"
    );
    let roots = match anchor {
        Anchor::HistoricalSummaries => ROOTS_BRANCH_SUMMARIES,
        a => bail!("no period entries for anchor {a:?}"),
    };
    Ok((roots, depth(fork.execution_gindex()) as usize))
}

/// SHA-256 of two 32-byte nodes: one step of an SSZ Merkle tree.
pub fn sha256_pair(a: &B256, b: &B256) -> B256 {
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

    /// Checks `block_hash` against the beacon block of `slot` under `block_summary_root`,
    /// `historical_summaries[period − capella_period].block_summary_root`: up to Fulu that it
    /// is the execution block of `slot`; in Gloas that it is the execution block the bid of
    /// `slot` builds on (its `parent_block_hash`), which is the canonical execution block
    /// before `slot`'s own. So a Gloas block is checked against the entry of the next
    /// execution block's slot, never its own ([`BeaconEras::proves_parent`]): a caller that
    /// passed a block's own Gloas slot would be told that its **parent** is that block.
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
    use alloy_primitives::keccak256;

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
    fn a_fork_after_gloas_is_refused() {
        let (hash, entry, root) = period(8_626_176, Fork::Deneb);
        let e = Entry::decode(&[1; ENTRY_SIZE], Anchor::HistoricalSummaries, Fork::Later);
        assert!(format!("{:#}", e.unwrap_err()).contains("after Gloas"));
        assert!(
            entry
                .encode(Anchor::HistoricalSummaries, Fork::Later)
                .is_err()
        );
        assert!(
            entry
                .verify_summaries(&hash, 8_626_176, Fork::Later, &root)
                .is_err()
        );
    }

    #[test]
    fn gloas_starts_a_period_and_its_entries_prove_the_parent() {
        let m = BeaconEras::mainnet();
        // Epoch 505,600 is the first slot of period 1,975, at 2027-01-26 14:40:23 UTC.
        let gloas = 505_600 * 32;
        assert_eq!(gloas, 1_975 * SLOTS_PER_PERIOD);
        assert_eq!(m.genesis_time + 12 * gloas, 1_800_974_423);
        assert_eq!(m.fork_at(gloas - 1), Some(Fork::Fulu));
        assert_eq!(m.fork_at(gloas), Some(Fork::Gloas));
        assert!(!m.proves_parent(gloas - 1) && m.proves_parent(gloas));
        let s = BeaconEras::for_chain(11_155_111).unwrap();
        assert_eq!(353_024 * 32, 1_379 * SLOTS_PER_PERIOD);
        assert_eq!(s.fork_at(1_379 * SLOTS_PER_PERIOD), Some(Fork::Gloas));
        assert_eq!(56_832 * 32 / SLOTS_PER_PERIOD, s.capella_period);
        // A fork a node schedules after Gloas stops blocks1 there, and proves nothing.
        let mut later = m.clone();
        later.stop_before(gloas + 10 * SLOTS_PER_PERIOD);
        assert_eq!(
            later.fork_at(gloas + 10 * SLOTS_PER_PERIOD),
            Some(Fork::Later)
        );
        assert_eq!(later.fork_at(gloas), Some(Fork::Gloas));
        // A Gloas entry is as long as the bid's parent hash is deep, and verifies as any other.
        let slot = gloas + 77;
        let (parent, entry, root) = period(slot, Fork::Gloas);
        assert_eq!(entry.execution_branch.len(), 14);
        let bytes = entry
            .encode(Anchor::HistoricalSummaries, Fork::Gloas)
            .unwrap();
        let decoded = Entry::decode(&bytes, Anchor::HistoricalSummaries, Fork::Gloas)
            .unwrap()
            .unwrap();
        decoded
            .verify_summaries(&parent, slot, Fork::Gloas, &root)
            .unwrap();
        // Read as a Fulu entry, two siblings are in the padding.
        assert!(Entry::decode(&bytes, Anchor::HistoricalSummaries, Fork::Fulu).is_err());
    }
}
