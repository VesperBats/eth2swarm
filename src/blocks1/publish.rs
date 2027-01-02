//! What blocks1 publishes for each block, in order (`docs/blocks1.md`, "Publishing"): pure
//! values, which the follower hands to the dataset's sink.
//!
//! Each step returns **files** and **records**. The files (bodies, lean receipts, group
//! headers, period proofs) are deterministic objects: the follower stores them first, and a
//! resumed run builds them byte for byte again. The records (header, origin, group, period
//! and end records) are the sink's barriers (`src/sink.rs`, *Order*): the follower saves them
//! with the state, then puts them in the order given, so a record exists only after every
//! file it names and every record before it.
//!
//! The order the reader relies on: the origin right after the first header record; a group
//! record before the header record of the next group's first block; a period record before
//! the header record of the next period's first block ([`Publisher::period`] before
//! [`Publisher::block`]); the end record after the last period record.

use alloy::consensus::{Header, ReceiptEnvelope};
use alloy::primitives::{B256, Bytes};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

use super::beacon::{BeaconEras, ENTRY_SIZE, Entry, Fork, SLOTS_PER_PERIOD};
use super::codec::FileRef;
use super::layout::{
    Anchor, EndRecord, GROUP_BLOCKS, GroupRecord, HeaderRecord, OriginRecord, PeriodRecord, end_id,
    group_id, header_id, origin_id, period_id,
};
use super::pack::{Compression, pack};
use super::receipts;
use crate::chain::{Body, check_body};
use crate::swarm::file::file_reference;

/// A file to store (`POST /bytes`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct File {
    pub reference: B256,
    pub data: Vec<u8>,
}

impl File {
    fn new(data: Vec<u8>) -> Self {
        Self {
            reference: file_reference(&data),
            data,
        }
    }
}

/// A record: one SOC the sink signs, put with `put_record`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub identifier: B256,
    pub payload: Vec<u8>,
}

/// What one step publishes, and the state after it. The files are stored in any order, all
/// before the first record; the records are put in this order. The state becomes the
/// publisher's once the caller has saved it with the step's records ([`Publisher::commit`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Planned {
    pub files: Vec<File>,
    pub records: Vec<Record>,
    pub state: State,
}

/// The last block published.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Last {
    pub number: u64,
    pub hash: B256,
    /// Its period.
    pub period: u64,
}

/// What blocks1 keeps in the follower's state file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    /// The origin: the first block and its hash, once published.
    pub origin: Option<(u64, B256)>,
    pub last: Option<Last>,
    /// The header RLPs of the open group, oldest first.
    pub group: Vec<Bytes>,
    /// The first block the dataset holds in the last block's period.
    pub period_first: Option<u64>,
    /// The slots of the blocks the dataset holds in the last block's period, as offsets into
    /// the period: its proofs file has an entry at each of them and nowhere else.
    pub period_slots: Vec<u16>,
    /// The last period whose record is published.
    pub period_done: Option<u64>,
    /// The end record is published: nothing follows it.
    pub ended: bool,
    /// How the next block's body and receipts files are stored (`--blocks1-codec`). A state
    /// from before codecs has none, and keeps it unless a run asks for another.
    #[serde(default)]
    pub codec: Compression,
}

/// blocks1's publisher for one chain.
#[derive(Clone)]
pub struct Publisher {
    chain_id: u64,
    eras: BeaconEras,
    state: State,
}

impl Publisher {
    pub fn new(chain_id: u64, state: State) -> Result<Self> {
        Ok(Self {
            chain_id,
            eras: BeaconEras::for_chain(chain_id)?,
            state,
        })
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    pub fn chain_id(&self) -> u64 {
        self.chain_id
    }

    /// See [`BeaconEras::stop_before`].
    pub fn stop_before(&mut self, slot: u64) {
        self.eras.stop_before(slot);
    }

    /// Takes the state a step planned, once the caller has saved it with the step's records.
    pub fn commit(&mut self, state: State) {
        self.state = state;
    }

    /// The period whose record is due before `next` (the next block, or the block whose
    /// arrival ends the dataset): the last block's period, if `next` lies in a later one and
    /// that period's record is not out yet. [`Publisher::period`] publishes it.
    pub fn period_due(&self, next: &Header) -> Result<Option<u64>> {
        let Some(last) = self.state.last else {
            return Ok(None);
        };
        let next_period = self.eras.slot_of(next.timestamp)? / SLOTS_PER_PERIOD;
        Ok(
            (next_period > last.period && self.state.period_done != Some(last.period))
                .then_some(last.period),
        )
    }

    /// The objects of block `header`: its body and lean receipts files, then its header
    /// record, the origin with the dataset's first block, and the group file and record
    /// with a group's last block. The block's body and receipts must be the header's; they
    /// are checked again here, as a dataset checks what it publishes. Refused while a period
    /// record is due ([`Publisher::period_due`]) or after the end.
    pub fn block(
        &self,
        header: &Header,
        body: &Body,
        receipts: &[ReceiptEnvelope],
    ) -> Result<Planned> {
        let number = header.number;
        ensure!(
            !self.state.ended,
            "blocks1 has ended: block {number} after it"
        );
        if let Some(p) = self.period_due(header)? {
            anyhow::bail!("blocks1: period {p}'s record is due before block {number}");
        }
        let hash = header.hash_slow();
        if let Some(last) = self.state.last {
            ensure!(
                number == last.number + 1,
                "blocks1: block {number} after block {}",
                last.number
            );
            ensure!(
                header.parent_hash == last.hash,
                "blocks1: block {number}'s parent is {}, block {} was {}",
                header.parent_hash,
                last.number,
                last.hash
            );
        }
        check_body(header, body)?;
        receipts::check(header, receipts)?;
        let anchor = self.eras.anchor_for(number, header.timestamp)?;
        ensure!(
            anchor == Anchor::HistoricalSummaries,
            "blocks1: block {number} needs anchor {anchor:?}, which is specified but not built"
        );
        let slot = self.eras.slot_of(header.timestamp)?;
        let period = slot / SLOTS_PER_PERIOD;
        // The whole period, not the block's slot: a period that a fork without a layout
        // starts inside could be neither closed nor ended, so blocks1 stops at the boundary
        // before it.
        let period_end = (period + 1) * SLOTS_PER_PERIOD - 1;
        ensure!(
            self.eras.fork_at(period_end) < Some(Fork::Later),
            "blocks1: block {number}'s period {period} reaches into a fork after Gloas, which \
             blocks1 does not verify yet"
        );

        let (body_file, body_codec) = pack(self.state.codec, alloy::rlp::encode(body))?;
        let (receipts_file, receipts_codec) = pack(self.state.codec, receipts::encode(receipts))?;
        let (body_file, receipts_file) = (File::new(body_file), File::new(receipts_file));
        let record = HeaderRecord {
            anchor,
            header: header.clone(),
            body: FileRef {
                reference: body_file.reference,
                codec: body_codec,
            },
            receipts: FileRef {
                reference: receipts_file.reference,
                codec: receipts_codec,
            },
        };
        let mut files = vec![body_file, receipts_file];
        let mut records = vec![Record {
            identifier: header_id(self.chain_id, number),
            payload: record.encode()?,
        }];

        let mut state = self.state.clone();
        if state.origin.is_none() {
            state.origin = Some((number, hash));
            records.push(Record {
                identifier: origin_id(self.chain_id),
                payload: OriginRecord {
                    first_block: number,
                    first_block_hash: hash,
                }
                .encode()?,
            });
        }
        if state.last.is_none_or(|l| l.period != period) {
            state.period_first = Some(number);
            state.period_slots.clear();
        }
        state.period_slots.push((slot % SLOTS_PER_PERIOD) as u16);
        state.group.push(alloy::rlp::encode(header).into());
        if number % GROUP_BLOCKS == GROUP_BLOCKS - 1 {
            let file = File::new(state.group.iter().flat_map(|h| h.iter().copied()).collect());
            let group = GroupRecord {
                first_block: number + 1 - state.group.len() as u64,
                count: state.group.len() as u8,
                headers_ref: file.reference,
            };
            records.push(Record {
                identifier: group_id(self.chain_id, number / GROUP_BLOCKS),
                payload: group.encode()?,
            });
            files.push(file);
            state.group.clear();
        }
        state.last = Some(Last {
            number,
            hash,
            period,
        });
        Ok(Planned {
            files,
            records,
            state,
        })
    }

    /// The objects of the last block's period, once `next`, a block of a later period, shows
    /// it closed ([`Publisher::period_due`]): its proofs file, then its record. `entries` holds
    /// one entry per slot: `Some` exactly at the slots of the blocks published in the period,
    /// `None` elsewhere. The record is permanent, so entries for other slots are refused, and
    /// so is a period no later block has closed.
    pub fn period(&self, next: &Header, period: u64, entries: &[Option<Entry>]) -> Result<Planned> {
        let (Some(last), Some(first)) = (self.state.last, self.state.period_first) else {
            anyhow::bail!("period {period}'s record before any block of it");
        };
        ensure!(
            next.number == last.number + 1 && next.parent_hash == last.hash,
            "period {period} closed by block {}, which does not follow block {}",
            next.number,
            last.number
        );
        ensure!(
            self.period_due(next)? == Some(period),
            "period {period}'s record is not due before block {}: the last block {} is in \
             period {}",
            next.number,
            last.number,
            last.period
        );
        ensure!(
            entries.len() as u64 == SLOTS_PER_PERIOD,
            "period {period} with {} entries",
            entries.len()
        );
        ensure!(
            period >= self.eras.capella_period,
            "period {period} is before Capella: its anchor is specified but not built"
        );
        let last_slot = (period + 1) * SLOTS_PER_PERIOD - 1;
        ensure!(
            self.eras.fork_at(last_slot) < Some(Fork::Later),
            "period {period} reaches into a fork after Gloas, which blocks1 does not verify yet"
        );
        let mut held = self
            .state
            .period_slots
            .iter()
            .map(|&s| s as usize)
            .peekable();
        for (i, e) in entries.iter().enumerate() {
            let at_block = held.next_if_eq(&i).is_some();
            ensure!(
                at_block == e.is_some(),
                "period {period}: slot {} {} a block the dataset holds, but its entry is {}",
                period * SLOTS_PER_PERIOD + i as u64,
                if at_block { "holds" } else { "holds no" },
                if e.is_some() { "set" } else { "empty" }
            );
        }
        let mut data = Vec::with_capacity(ENTRY_SIZE * entries.len());
        for (i, entry) in entries.iter().enumerate() {
            match entry {
                None => data.extend([0u8; ENTRY_SIZE]),
                Some(e) => {
                    let slot = period * SLOTS_PER_PERIOD + i as u64;
                    let fork = self
                        .eras
                        .fork_at(slot)
                        .ok_or_else(|| anyhow::anyhow!("slot {slot} before Bellatrix"))?;
                    data.extend(e.encode(Anchor::HistoricalSummaries, fork)?);
                }
            }
        }
        let file = File::new(data);
        let record = PeriodRecord {
            anchor: Anchor::HistoricalSummaries,
            period,
            first_block: first,
            last_block: last.number,
            proofs_ref: file.reference,
        };
        let mut state = self.state.clone();
        state.period_done = Some(period);
        Ok(Planned {
            records: vec![Record {
                identifier: period_id(self.chain_id, period),
                payload: record.encode()?,
            }],
            files: vec![file],
            state,
        })
    }

    /// Refuses an end after a block of a Gloas slot (`docs/blocks1.md`, open point 1): that
    /// block is proven by the entry of the block after it, which lies in the next period, and
    /// an ended dataset publishes no record of that period. Asked before the end waits.
    pub fn can_end(&self) -> Result<()> {
        let Some(last) = self.state.last else {
            return Ok(());
        };
        let slot = last.period * SLOTS_PER_PERIOD
            + self.state.period_slots.last().copied().unwrap_or(0) as u64;
        ensure!(
            !self.eras.proves_parent(slot),
            "blocks1 cannot end after block {} yet: it is a Gloas block, proven by the block \
             after it, whose entry belongs to the next period's record, which an ended dataset \
             does not publish (docs/blocks1.md, open point 1). Nothing of the end is published.",
            last.number
        );
        Ok(())
    }

    /// The end record, when the dataset stops for good on a period boundary: `next` is the
    /// first block after its last period, which is not published, and the last period's
    /// record must be out ([`Publisher::period`]).
    pub fn end(&self, next: &Header) -> Result<Planned> {
        ensure!(!self.state.ended, "blocks1 has ended already");
        self.can_end()?;
        let Some(last) = self.state.last else {
            anyhow::bail!("blocks1 ends before its first block");
        };
        ensure!(
            next.number == last.number + 1 && next.parent_hash == last.hash,
            "blocks1 ends at block {}, but block {} does not follow it",
            last.number,
            next.number
        );
        let next_period = self.eras.slot_of(next.timestamp)? / SLOTS_PER_PERIOD;
        ensure!(
            next_period > last.period,
            "blocks1 ends on a period boundary: block {} is in period {}, as block {} is",
            next.number,
            next_period,
            last.number
        );
        ensure!(
            self.state.period_done == Some(last.period),
            "blocks1 ends after period {}'s record",
            last.period
        );
        let mut state = self.state.clone();
        state.ended = true;
        Ok(Planned {
            files: vec![],
            records: vec![Record {
                identifier: end_id(self.chain_id),
                payload: EndRecord {
                    last_block: last.number,
                    last_block_hash: last.hash,
                    last_period: last.period,
                }
                .encode()?,
            }],
            state,
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use alloy::consensus::proofs::calculate_receipt_root;
    use alloy::primitives::Bloom;

    /// An empty mainnet block `number` at `slot` after `parent`, with every field a Fulu
    /// header has.
    pub(crate) fn block(number: u64, slot: u64, parent: B256) -> (Header, Body) {
        let body = Body {
            transactions: vec![],
            ommers: vec![],
            withdrawals: Some(Default::default()),
        };
        let header = Header {
            number,
            parent_hash: parent,
            timestamp: BeaconEras::mainnet().genesis_time + 12 * slot,
            transactions_root: alloy::consensus::proofs::calculate_transaction_root::<
                alloy::consensus::TxEnvelope,
            >(&[]),
            ommers_hash: body.calculate_ommers_root(),
            withdrawals_root: body.calculate_withdrawals_root(),
            receipts_root: calculate_receipt_root::<ReceiptEnvelope>(&[]),
            logs_bloom: Bloom::ZERO,
            base_fee_per_gas: Some(7),
            blob_gas_used: Some(0),
            excess_blob_gas: Some(0),
            parent_beacon_block_root: Some(B256::repeat_byte(2)),
            requests_hash: Some(B256::repeat_byte(3)),
            ..Default::default()
        };
        (header, body)
    }

    /// First slot of period 1,700 (Fulu).
    pub(crate) const SLOT0: u64 = 1_700 * SLOTS_PER_PERIOD;

    /// Plans a block and commits it, as the follower does once its records are saved.
    fn run(p: &mut Publisher, h: &Header, b: &Body) -> Result<Planned> {
        let planned = p.block(h, b, &[])?;
        p.commit(planned.state.clone());
        Ok(planned)
    }

    /// Entries for a Fulu period with an entry at each of `slots` (offsets).
    fn entries(slots: &[usize]) -> Vec<Option<Entry>> {
        let mut e = vec![None; SLOTS_PER_PERIOD as usize];
        for &s in slots {
            e[s] = Some(Entry {
                beacon_block_root: B256::repeat_byte(1),
                roots_branch: vec![
                    B256::repeat_byte(2);
                    super::super::beacon::ROOTS_BRANCH_SUMMARIES
                ],
                execution_branch: vec![B256::repeat_byte(3); 12],
            });
        }
        e
    }

    fn ids(records: &[Record]) -> Vec<B256> {
        records.iter().map(|r| r.identifier).collect()
    }

    #[test]
    fn a_group_and_its_records() {
        // The dataset starts at block 20,000,062: a first group of two.
        let first = 20_000_062;
        let mut p = Publisher::new(1, State::default()).unwrap();
        let mut parent = B256::repeat_byte(9);
        let mut headers = Vec::new();
        for (i, n) in (first..first + 3).enumerate() {
            let (h, b) = block(n, SLOT0 + i as u64, parent);
            let planned = run(&mut p, &h, &b).unwrap();
            let rec = HeaderRecord::decode(&planned.records[0].payload, n).unwrap();
            assert_eq!(rec.hash(), h.hash_slow());
            assert_eq!(planned.files[0].reference, rec.body.reference);
            assert_eq!(
                (planned.files[1].reference, planned.files[1].data.as_slice()),
                (rec.receipts.reference, &[0xc0][..])
            );
            assert_eq!(planned.records[0].payload[4], 11, "no codec: kind 11");
            match i {
                0 => assert_eq!(ids(&planned.records), [header_id(1, n), origin_id(1)]),
                1 => {
                    // The group's last block: its record after the header record.
                    assert_eq!(
                        ids(&planned.records),
                        [header_id(1, n), group_id(1, 312_500)]
                    );
                    let g = GroupRecord::decode(&planned.records[1].payload, 312_500).unwrap();
                    assert_eq!((g.first_block, g.count), (first, 2));
                    assert_eq!(planned.files[2].reference, g.headers_ref);
                    let rlp = alloy::rlp::encode(&h);
                    assert_eq!(
                        planned.files[2].data,
                        [headers.concat::<u8>(), rlp].concat()
                    );
                }
                _ => assert_eq!(ids(&planned.records), [header_id(1, n)]),
            }
            headers.push(alloy::rlp::encode(&h));
            parent = h.hash_slow();
        }
        assert_eq!(p.state().group.len(), 1);
        assert_eq!(p.state().origin.unwrap().0, first);
        assert_eq!(p.state().period_first, Some(first));
    }

    #[test]
    fn a_gap_or_another_parent_is_refused() {
        let mut p = Publisher::new(1, State::default()).unwrap();
        let (h, b) = block(20_000_100, SLOT0, B256::ZERO);
        run(&mut p, &h, &b).unwrap();
        let hash = h.hash_slow();
        let (h, b) = block(20_000_102, SLOT0 + 2, hash);
        assert!(run(&mut p, &h, &b).is_err());
        let (h, b) = block(20_000_101, SLOT0 + 1, B256::repeat_byte(1));
        assert!(run(&mut p, &h, &b).is_err());
        // A failed block leaves the state as it was.
        assert_eq!(p.state().last.unwrap().hash, hash);
        let (h, b) = block(20_000_101, SLOT0 + 1, hash);
        run(&mut p, &h, &b).unwrap();
    }

    #[test]
    fn a_zstd_dataset_packs_its_files_and_names_their_codecs() {
        let state = State {
            codec: Compression::Zstd,
            ..State::default()
        };
        let mut p = Publisher::new(1, state).unwrap();
        let (h, b) = block(20_000_062, SLOT0, B256::ZERO);
        let planned = run(&mut p, &h, &b).unwrap();
        assert_eq!(planned.records[0].payload[4], 28);
        let rec = HeaderRecord::decode(&planned.records[0].payload, 20_000_062).unwrap();
        for (f, raw, r) in [
            (&planned.files[0], alloy::rlp::encode(&b), rec.body),
            (&planned.files[1], vec![0xc0], rec.receipts),
        ] {
            assert_eq!(f.reference, r.reference);
            assert_eq!(r.codec.length(), Some(raw.len() as u32));
            assert_eq!(r.codec.decode(f.data.clone()).unwrap(), raw);
        }
        assert_eq!(p.state().codec, Compression::Zstd);
    }

    #[test]
    fn a_state_from_before_codecs_stores_files_as_they_are() {
        let mut v = serde_json::to_value(State::default()).unwrap();
        v.as_object_mut().unwrap().remove("codec");
        let s: State = serde_json::from_value(v).unwrap();
        assert_eq!(s.codec, Compression::None);
        let v = serde_json::to_value(State {
            codec: Compression::Zstd,
            ..State::default()
        })
        .unwrap();
        assert_eq!(v["codec"], "zstd");
    }

    #[test]
    fn a_resumed_publisher_builds_the_same_objects() {
        for codec in [Compression::None, Compression::Zstd] {
            resumed_publisher_builds_the_same_objects(codec);
        }
    }

    fn resumed_publisher_builds_the_same_objects(codec: Compression) {
        let mut a = Publisher::new(
            1,
            State {
                codec,
                ..State::default()
            },
        )
        .unwrap();
        let mut parent = B256::ZERO;
        let mut saved = None;
        let mut want = Vec::new();
        for (i, n) in (20_000_060..20_000_070).enumerate() {
            let (h, b) = block(n, SLOT0 + i as u64, parent);
            if n == 20_000_062 {
                saved = Some(serde_json::to_string(a.state()).unwrap());
            }
            let planned = run(&mut a, &h, &b).unwrap();
            if n >= 20_000_062 {
                want.push(planned);
            }
            parent = h.hash_slow();
        }
        let state: State = serde_json::from_str(&saved.unwrap()).unwrap();
        let mut b2 = Publisher::new(1, state).unwrap();
        parent = b2.state().last.unwrap().hash;
        for (i, n) in (20_000_062..20_000_070).enumerate() {
            let (h, b) = block(n, SLOT0 + 2 + i as u64, parent);
            assert_eq!(run(&mut b2, &h, &b).unwrap(), want[i], "block {n}");
            parent = h.hash_slow();
        }
    }

    #[test]
    fn eras_not_built_are_refused() {
        let p = Publisher::new(1, State::default()).unwrap();
        let (mut h, b) = block(15_537_000, 0, B256::ZERO);
        h.timestamp = 0;
        let e = p.block(&h, &b, &[]).unwrap_err().to_string();
        assert!(e.contains("Accumulator"), "{e}");
    }

    #[test]
    fn a_period_that_a_fork_after_gloas_starts_in_is_refused() {
        let mut p = Publisher::new(1, State::default()).unwrap();
        // A fork without a layout inside period 1,700: its first blocks are refused too, so
        // that blocks1 stops at period 1,699's end, which it can still close and end on.
        p.stop_before(SLOT0 + 100);
        let (h, b) = block(20_000_000, SLOT0 + 5, B256::ZERO);
        let e = p.block(&h, &b, &[]).unwrap_err().to_string();
        assert!(e.contains("reaches into a fork after Gloas"), "{e}");
        let (h, b) = block(20_000_000, SLOT0 - 5, B256::ZERO);
        p.block(&h, &b, &[]).unwrap();
    }

    #[test]
    fn gloas_periods_are_published_but_not_ended_on() {
        // Mainnet's first Gloas period, 1,975: two blocks in it, then one in 1,976.
        let gloas = 1_975 * SLOTS_PER_PERIOD;
        let mut p = Publisher::new(1, State::default()).unwrap();
        let (h0, b0) = block(30_000_000, gloas + 5, B256::ZERO);
        run(&mut p, &h0, &b0).unwrap();
        let (h1, b1) = block(30_000_001, gloas + 7, h0.hash_slow());
        run(&mut p, &h1, &b1).unwrap();
        let (next, body) = block(30_000_002, gloas + SLOTS_PER_PERIOD, h1.hash_slow());
        // Its entries have the 14 siblings of a bid's parent hash; a Fulu entry is refused.
        let entry = |siblings: usize| {
            let mut e = vec![None; SLOTS_PER_PERIOD as usize];
            for slot in [5, 7] {
                e[slot] = Some(Entry {
                    beacon_block_root: B256::repeat_byte(1),
                    roots_branch: vec![
                        B256::repeat_byte(2);
                        super::super::beacon::ROOTS_BRANCH_SUMMARIES
                    ],
                    execution_branch: vec![B256::repeat_byte(3); siblings],
                });
            }
            e
        };
        assert!(p.period(&next, 1_975, &entry(12)).is_err());
        // An end after a Gloas block is refused, before and after its period's record.
        let e = p.can_end().unwrap_err().to_string();
        assert!(e.contains("Gloas block"), "{e}");
        let planned = p.period(&next, 1_975, &entry(14)).unwrap();
        assert_eq!(planned.files[0].data.len(), ENTRY_SIZE * 8192);
        p.commit(planned.state);
        assert!(p.end(&next).is_err());
        run(&mut p, &next, &body).unwrap();
        // The last block before Gloas can be ended on: its own slot's entry proves it.
        let mut p = Publisher::new(1, State::default()).unwrap();
        let (h, b) = block(29_999_999, gloas - 1, B256::ZERO);
        run(&mut p, &h, &b).unwrap();
        p.can_end().unwrap();
    }

    #[test]
    fn a_period_record_comes_before_the_next_period() {
        let first = 20_000_000;
        let mut p = Publisher::new(1, State::default()).unwrap();
        // Two blocks at the end of period 1,700, then one in 1,701.
        let (h0, b0) = block(first, SLOT0 + SLOTS_PER_PERIOD - 2, B256::ZERO);
        let (h1, b1) = block(first + 1, SLOT0 + SLOTS_PER_PERIOD - 1, h0.hash_slow());
        let (h2, b2) = block(first + 2, SLOT0 + SLOTS_PER_PERIOD + 1, h1.hash_slow());
        // No period record before its blocks.
        assert!(p.period(&h0, 1_700, &entries(&[])).is_err());
        run(&mut p, &h0, &b0).unwrap();
        assert_eq!(p.period_due(&h1).unwrap(), None);
        // Not one block early: h1 is in the period still.
        assert!(p.period(&h1, 1_700, &entries(&[8190])).is_err());
        run(&mut p, &h1, &b1).unwrap();
        assert_eq!(p.period_due(&h2).unwrap(), Some(1_700));
        let e = p.block(&h2, &b2, &[]).unwrap_err().to_string();
        assert!(e.contains("period 1700's record is due"), "{e}");
        let held = [8190, 8191];
        assert!(p.period(&h2, 1_699, &entries(&held)).is_err());
        assert!(p.period(&h2, 1_700, &entries(&held)[1..]).is_err());
        // Closed by a block that does not follow.
        let (other, _) = block(first + 2, SLOT0 + SLOTS_PER_PERIOD + 1, B256::ZERO);
        assert!(p.period(&other, 1_700, &entries(&held)).is_err());
        // An entry missing at a block's slot, or set where the dataset holds no block.
        assert!(p.period(&h2, 1_700, &entries(&[8191])).is_err());
        assert!(p.period(&h2, 1_700, &entries(&[8189, 8190, 8191])).is_err());
        let planned = p.period(&h2, 1_700, &entries(&held)).unwrap();
        assert_eq!(ids(&planned.records), [period_id(1, 1_700)]);
        let rec = PeriodRecord::decode(&planned.records[0].payload, 1_700).unwrap();
        assert_eq!((rec.first_block, rec.last_block), (first, first + 1));
        assert_eq!(rec.proofs_ref, planned.files[0].reference);
        p.commit(planned.state);
        assert_eq!(p.period_due(&h2).unwrap(), None);
        assert!(p.period(&h2, 1_700, &entries(&held)).is_err());
        run(&mut p, &h2, &b2).unwrap();
        assert_eq!(p.state().period_first, Some(first + 2));
    }

    #[test]
    fn the_end_follows_the_last_period_record() {
        let first = 20_000_000;
        let mut p = Publisher::new(1, State::default()).unwrap();
        let (h0, b0) = block(first, SLOT0 + SLOTS_PER_PERIOD - 1, B256::ZERO);
        run(&mut p, &h0, &b0).unwrap();
        let (same, _) = block(first + 1, SLOT0 + SLOTS_PER_PERIOD - 1, h0.hash_slow());
        let (next, _) = block(first + 1, SLOT0 + SLOTS_PER_PERIOD, h0.hash_slow());
        // Not on a period boundary, and not before the period record.
        assert!(p.end(&same).is_err());
        assert!(p.end(&next).is_err());
        let planned = p.period(&next, 1_700, &entries(&[8191])).unwrap();
        p.commit(planned.state);
        let planned = p.end(&next).unwrap();
        assert_eq!(ids(&planned.records), [end_id(1)]);
        let e = EndRecord::decode(&planned.records[0].payload).unwrap();
        assert_eq!(
            (e.last_block, e.last_block_hash, e.last_period),
            (first, h0.hash_slow(), 1_700)
        );
        p.commit(planned.state);
        assert!(p.end(&next).is_err());
        let e = p.block(&next, &b0, &[]).unwrap_err().to_string();
        assert!(e.contains("ended"), "{e}");
    }
}
