//! What blocks1 publishes for each block, in order (`docs/blocks1.md`, "Publishing"): pure
//! values, which the follower hands to the dataset's sink stage by stage.
//!
//! Every object is deterministic, so blocks1 writes nothing ahead: a resumed run builds the
//! same objects for the block after the last one saved, and its state needs only where it
//! stands and the headers of the open group.

use alloy::consensus::{Header, ReceiptEnvelope};
use alloy::primitives::{B256, Bytes, keccak256};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

use super::beacon::{ChainSpec, ENTRY_SIZE, Entry, SLOTS_PER_PERIOD};
use super::layout::{
    Anchor, GROUP_BLOCKS, GroupRecord, HeaderRecord, OriginRecord, PeriodRecord, group_id,
    header_id, origin_id, period_id,
};
use super::receipts;
use crate::chain::{Body, check_body};
use crate::swarm::file::file_reference;

/// One object to store: a file (`POST /bytes`) or a SOC the sink signs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Obj {
    File { reference: B256, data: Vec<u8> },
    Soc { identifier: B256, payload: Vec<u8> },
}

impl Obj {
    fn file(data: Vec<u8>) -> Self {
        Self::File {
            reference: file_reference(&data),
            data,
        }
    }
}

/// Objects in stages: a stage's objects may be stored in any order among themselves, and
/// every one of them before any object of the next stage.
pub type Stages = Vec<Vec<Obj>>;

/// What blocks1 keeps in the follower's state file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    /// The origin: the first block and its hash, once published.
    pub origin: Option<(u64, B256)>,
    /// The last block published and its hash.
    pub last: Option<(u64, B256)>,
    /// The header RLPs of the open group, oldest first.
    pub group: Vec<Bytes>,
}

/// A block's objects and the state to save once every one of them is stored.
#[derive(Debug)]
pub struct Planned {
    pub stages: Stages,
    pub state: State,
}

/// blocks1's publisher for one chain.
pub struct Publisher {
    chain_id: u64,
    spec: ChainSpec,
    state: State,
}

impl Publisher {
    pub fn new(chain_id: u64, state: State) -> Result<Self> {
        Ok(Self {
            chain_id,
            spec: ChainSpec::for_chain(chain_id)?,
            state,
        })
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    /// The objects of the next block, in stages, and the state after it. The block's body and
    /// receipts must be the header's; they are checked again here, as a dataset checks what it
    /// publishes. Nothing changes until the caller has stored every stage and calls
    /// [`Publisher::commit`] with the planned state, which it saves: a crash before leaves
    /// the block to be planned again.
    pub fn block(
        &self,
        header: &Header,
        body: &Body,
        receipts: &[ReceiptEnvelope],
    ) -> Result<Planned> {
        let number = header.number;
        let header_rlp = alloy::rlp::encode(header);
        let hash = keccak256(&header_rlp);
        if let Some((last, last_hash)) = self.state.last {
            ensure!(
                number == last + 1,
                "blocks1: block {number} after block {last}"
            );
            ensure!(
                header.parent_hash == last_hash,
                "blocks1: block {number}'s parent is {}, block {last} was {last_hash}",
                header.parent_hash
            );
        }
        check_body(header, body)?;
        receipts::check(header, receipts)?;
        let anchor = self.spec.anchor_for(number, header.timestamp)?;
        ensure!(
            anchor == Anchor::HistoricalSummaries,
            "blocks1: block {number} needs anchor {anchor:?}, which is specified but not built"
        );
        let slot = self.spec.slot_of(header.timestamp)?;
        let fork = self.spec.fork_at(slot);
        ensure!(
            fork < Some(super::beacon::Fork::Gloas),
            "blocks1: block {number} is in Gloas, which blocks1 does not verify yet"
        );

        let body_file = Obj::file(alloy::rlp::encode(body));
        let receipts_file = Obj::file(receipts::encode(receipts));
        let reference = |o: &Obj| match o {
            Obj::File { reference, .. } => *reference,
            Obj::Soc { .. } => unreachable!(),
        };
        let record = HeaderRecord {
            anchor,
            header_rlp: header_rlp.clone(),
            body_ref: reference(&body_file),
            receipts_ref: reference(&receipts_file),
        };
        let mut stages = vec![
            vec![body_file, receipts_file],
            vec![Obj::Soc {
                identifier: header_id(self.chain_id, number),
                payload: record.encode(),
            }],
        ];

        let mut state = self.state.clone();
        if state.origin.is_none() {
            state.origin = Some((number, hash));
            stages.push(vec![Obj::Soc {
                identifier: origin_id(self.chain_id),
                payload: OriginRecord {
                    first_block: number,
                    first_block_hash: hash,
                }
                .encode(),
            }]);
        }
        state.group.push(header_rlp.into());
        if number % GROUP_BLOCKS == GROUP_BLOCKS - 1 {
            let headers: Vec<u8> = state.group.iter().flat_map(|h| h.iter().copied()).collect();
            let file = Obj::file(headers);
            let record = GroupRecord {
                first_block: number + 1 - state.group.len() as u64,
                count: state.group.len() as u8,
                headers_ref: reference(&file),
            };
            stages.push(vec![file]);
            stages.push(vec![Obj::Soc {
                identifier: group_id(self.chain_id, number / GROUP_BLOCKS),
                payload: record.encode(),
            }]);
            state.group.clear();
        }
        state.last = Some((number, hash));
        Ok(Planned { stages, state })
    }

    /// Takes the state a [`Publisher::block`] planned, once its objects are stored.
    pub fn commit(&mut self, state: State) {
        self.state = state;
    }

    /// The objects of closed period `period`: its proofs file, then its record. `entries`
    /// holds one entry per slot (`None`: no block the dataset holds); `blocks` is the first and
    /// last block of the period that the dataset holds.
    pub fn period(
        &self,
        period: u64,
        entries: &[Option<Entry>],
        blocks: (u64, u64),
    ) -> Result<Stages> {
        ensure!(
            entries.len() as u64 == SLOTS_PER_PERIOD,
            "period {period} with {} entries",
            entries.len()
        );
        ensure!(
            period >= self.spec.capella_period,
            "period {period} is before Capella: its anchor is specified but not built"
        );
        ensure!(
            self.state.last.is_some_and(|(last, _)| last >= blocks.1),
            "period {period}'s record before its last block {}",
            blocks.1
        );
        ensure!(
            blocks.0 <= blocks.1 && self.state.origin.is_some_and(|(o, _)| o <= blocks.0),
            "period {period}: blocks {} to {} are not blocks the dataset holds",
            blocks.0,
            blocks.1
        );
        let last_slot = (period + 1) * SLOTS_PER_PERIOD - 1;
        ensure!(
            self.spec.fork_at(last_slot) < Some(super::beacon::Fork::Gloas),
            "period {period} reaches into Gloas, which blocks1 does not verify yet"
        );
        let mut data = Vec::with_capacity(ENTRY_SIZE * entries.len());
        for (i, entry) in entries.iter().enumerate() {
            match entry {
                None => data.extend([0u8; ENTRY_SIZE]),
                Some(e) => {
                    let slot = period * SLOTS_PER_PERIOD + i as u64;
                    let fork = self
                        .spec
                        .fork_at(slot)
                        .ok_or_else(|| anyhow::anyhow!("slot {slot} before Bellatrix"))?;
                    data.extend(e.encode(Anchor::HistoricalSummaries, fork)?);
                }
            }
        }
        let file = Obj::file(data);
        let Obj::File { reference, .. } = &file else {
            unreachable!()
        };
        let record = PeriodRecord {
            anchor: Anchor::HistoricalSummaries,
            period,
            first_block: blocks.0,
            last_block: blocks.1,
            proofs_ref: *reference,
        };
        Ok(vec![
            vec![file],
            vec![Obj::Soc {
                identifier: period_id(self.chain_id, period),
                payload: record.encode(),
            }],
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy::consensus::proofs::calculate_receipt_root;
    use alloy::primitives::Bloom;

    /// An empty mainnet block `number` after Capella with `parent`, and its hash.
    fn block(number: u64, parent: B256) -> (Header, Body, B256) {
        let body = Body {
            transactions: vec![],
            ommers: vec![],
            withdrawals: Some(Default::default()),
        };
        let spec = ChainSpec::mainnet();
        let header = Header {
            number,
            parent_hash: parent,
            // Slot 9,000,000 and on: Deneb.
            timestamp: spec.genesis_time + 12 * (9_000_000 + number),
            transactions_root: alloy::consensus::proofs::calculate_transaction_root::<
                alloy::consensus::TxEnvelope,
            >(&[]),
            ommers_hash: body.calculate_ommers_root(),
            withdrawals_root: body.calculate_withdrawals_root(),
            receipts_root: calculate_receipt_root::<ReceiptEnvelope>(&[]),
            logs_bloom: Bloom::ZERO,
            ..Default::default()
        };
        let hash = keccak256(alloy::rlp::encode(&header));
        (header, body, hash)
    }

    /// Plans a block and commits it, as the follower does once its stages are stored.
    pub(crate) fn run(p: &mut Publisher, h: &Header, b: &Body) -> Result<Stages> {
        let planned = p.block(h, b, &[])?;
        p.commit(planned.state);
        Ok(planned.stages)
    }

    fn socs(stage: &[Obj]) -> Vec<B256> {
        stage
            .iter()
            .filter_map(|o| match o {
                Obj::Soc { identifier, .. } => Some(*identifier),
                Obj::File { .. } => None,
            })
            .collect()
    }

    #[test]
    fn a_group_in_stages() {
        // The dataset starts at block 20,000,062: a first group of two.
        let first = 20_000_062;
        let mut p = Publisher::new(1, State::default()).unwrap();
        let mut parent = B256::repeat_byte(9);
        let mut headers = Vec::new();
        for n in first..first + 3 {
            let (h, b, hash) = block(n, parent);
            let stages = run(&mut p, &h, &b).unwrap();
            // Body and receipts, then the header record.
            assert_eq!(stages[0].len(), 2);
            assert_eq!(socs(&stages[1]), [header_id(1, n)]);
            let Obj::Soc { payload, .. } = &stages[1][0] else {
                panic!()
            };
            let rec = HeaderRecord::decode(payload).unwrap();
            assert_eq!(keccak256(&rec.header_rlp), hash);
            let Obj::File { reference, data } = &stages[0][1] else {
                panic!()
            };
            assert_eq!(
                (*reference, data.as_slice()),
                (rec.receipts_ref, &[0xc0][..])
            );
            match n - first {
                0 => assert_eq!(socs(&stages[2]), [origin_id(1)]),
                1 => {
                    // The group's last block: its file, then its record.
                    assert_eq!(stages.len(), 4);
                    assert!(socs(&stages[2]).is_empty());
                    let Obj::Soc {
                        identifier,
                        payload,
                    } = &stages[3][0]
                    else {
                        panic!()
                    };
                    assert_eq!(*identifier, group_id(1, 312_500));
                    let g = GroupRecord::decode(payload, 312_500).unwrap();
                    assert_eq!((g.first_block, g.count), (first, 2));
                    let Obj::File { reference, data } = &stages[2][0] else {
                        panic!()
                    };
                    assert_eq!(*reference, g.headers_ref);
                    assert_eq!(
                        *data,
                        headers
                            .concat::<u8>()
                            .into_iter()
                            .chain(rec.header_rlp.clone())
                            .collect::<Vec<_>>()
                    );
                }
                _ => assert_eq!(stages.len(), 2),
            }
            headers.push(rec.header_rlp);
            parent = hash;
        }
        assert_eq!(p.state().group.len(), 1);
        assert_eq!(p.state().origin.unwrap().0, first);
    }

    #[test]
    fn a_gap_or_another_parent_is_refused() {
        let mut p = Publisher::new(1, State::default()).unwrap();
        let (h, b, hash) = block(20_000_100, B256::ZERO);
        run(&mut p, &h, &b).unwrap();
        let (h, b, _) = block(20_000_102, hash);
        assert!(run(&mut p, &h, &b).is_err());
        let (h, b, _) = block(20_000_101, B256::repeat_byte(1));
        assert!(run(&mut p, &h, &b).is_err());
        // A failed block leaves the state as it was.
        assert_eq!(p.state().last.unwrap(), (20_000_100, hash));
        let (h, b, _) = block(20_000_101, hash);
        run(&mut p, &h, &b).unwrap();
    }

    #[test]
    fn a_resumed_publisher_builds_the_same_objects() {
        let mut a = Publisher::new(1, State::default()).unwrap();
        let mut parent = B256::ZERO;
        let mut saved = None;
        let mut want = Vec::new();
        for n in 20_000_060..20_000_070 {
            let (h, b, hash) = block(n, parent);
            if n == 20_000_062 {
                saved = Some(serde_json::to_string(a.state()).unwrap());
            }
            let stages = run(&mut a, &h, &b).unwrap();
            if n >= 20_000_062 {
                want.push(stages);
            }
            parent = hash;
        }
        let state: State = serde_json::from_str(&saved.unwrap()).unwrap();
        let mut b2 = Publisher::new(1, state).unwrap();
        parent = match b2.state().last {
            Some((_, h)) => h,
            None => unreachable!(),
        };
        for (i, n) in (20_000_062..20_000_070).enumerate() {
            let (h, b, hash) = block(n, parent);
            assert_eq!(run(&mut b2, &h, &b).unwrap(), want[i], "block {n}");
            parent = hash;
        }
    }

    #[test]
    fn eras_not_built_are_refused() {
        let mut p = Publisher::new(1, State::default()).unwrap();
        let (mut h, b, _) = block(15_537_000, B256::ZERO);
        h.timestamp = 0;
        let e = run(&mut p, &h, &b).unwrap_err().to_string();
        assert!(e.contains("Accumulator"), "{e}");
        assert!(p.period(757, &vec![None; 8192], (1, 1)).is_err());
    }

    #[test]
    fn a_period_waits_for_its_last_block() {
        let mut p = Publisher::new(1, State::default()).unwrap();
        let (h, b, _) = block(20_000_000, B256::ZERO);
        // Planned but not committed: the block is not the dataset's yet.
        let planned = p.block(&h, &b, &[]).unwrap();
        assert!(
            p.period(1_100, &vec![None; 8192], (20_000_000, 20_000_000))
                .is_err()
        );
        p.commit(planned.state);
        assert!(
            p.period(1_100, &vec![None; 8192], (20_000_001, 20_000_000))
                .is_err()
        );
        assert!(
            p.period(1_100, &vec![None; 8192], (19_999_999, 20_000_000))
                .is_err()
        );
        // Its file and record are built in `read`'s tests, which verify blocks from them.
        let e = p.period(1_100, &vec![None; 8192], (20_000_000, 20_000_001));
        assert!(e.unwrap_err().to_string().contains("before its last block"));
        assert!(
            p.period(1_100, &vec![None; 8191], (20_000_000, 20_000_000))
                .is_err()
        );
    }
}
