//! Building addr1's tip index (`docs/address-index.md`, "Tip index (unfinalized blocks)"):
//! the pieces and anchors `ethswarm head` publishes for blocks not final yet. The records are
//! `ethswarm_verify::addr::tip`'s.

use std::collections::{BTreeMap, btree_map};
use std::time::Duration;

use alloy::primitives::B256;
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use tokio::time::Instant;

pub use ethswarm_verify::addr::tip::*;

use super::detect::Appearance;
use super::layout::{
    AddressRecord, BUCKET_TARGET, BucketBody, Entries, Entry, PAGE_SIZE, SPILL_INLINE_MAX,
    bucket_pages_file, entries_len, spill_file,
};
use super::slice::{bucket_of, fingerprint};
use crate::sink::Object;
use crate::swarm::file::file_reference;

/// The blocks below the newest one whose groups the publisher remembers: what an anchor names,
/// with room for reorgs.
const REMEMBER: u64 = 2 * ANCHOR_GROUPS * GROUP_BLOCKS;

/// The same for single blocks, of which an anchor names those of the open group, and for the
/// appearances kept in memory.
const KEEP: u64 = 4 * GROUP_BLOCKS;

/// Groups built below the published ones per block, when an anchor's are not there yet (the
/// first run, or after a long stop): 8 blocks each to fetch, so that the head is not held up.
const BACKFILL: usize = 2;

/// How long the node is not asked again after a read failed.
const QUIET: Duration = Duration::from_secs(60);

/// The same after a block's time for reads was used up, or the node did not have a block: with
/// the reads before it less than a slot of 12 seconds, so that at the head every block goes on with them, and a step that
/// publishes many blocks does not wait for each.
const PAUSE: Duration = Duration::from_secs(5);

/// Keeps of `all` (one block's appearances) what the tip index holds.
pub fn tip_appearances(all: Vec<Appearance>) -> Vec<Appearance> {
    all.into_iter()
        .filter_map(|mut a| {
            a.roles &= TIP_ROLES;
            (a.roles != 0).then_some(a)
        })
        .collect()
}

/// One block as the index is built from it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Indexed {
    pub number: u64,
    pub parent: B256,
    /// [`tip_appearances`] of the block.
    pub appearances: Vec<Appearance>,
}

/// A piece built: its bucket count, and the files and buckets to publish.
pub struct Built {
    pub buckets: u32,
    pub objects: Vec<Object>,
}

/// Builds the piece of level `level` that ends at block `last`, hash `hash`, from the
/// appearances of its blocks.
pub fn build<'a>(
    chain_id: u64,
    level: u8,
    last: u64,
    hash: &B256,
    appearances: impl IntoIterator<Item = &'a Appearance>,
) -> Result<Built> {
    let first = first_of(level, last)?;
    let mut by_address: BTreeMap<_, BTreeMap<(u64, u32), u8>> = BTreeMap::new();
    for a in appearances {
        ensure!(
            (first..=last).contains(&a.block) && a.roles != 0 && a.roles & !TIP_ROLES == 0,
            "an appearance in block {} with roles {:#04x}, in the piece {first}..={last}",
            a.block,
            a.roles
        );
        let entries = by_address.entry(a.address).or_default();
        *entries.entry((a.block, a.slot)).or_default() |= a.roles;
    }
    let mut files = BTreeMap::new();
    let mut total = 0;
    // `(address hash, address, record)`.
    let mut records = Vec::with_capacity(by_address.len());
    for (address, entries) in by_address {
        let entries: Vec<Entry> = entries
            .into_iter()
            .map(|((block, slot), roles)| Entry { block, slot, roles })
            .collect();
        let entries = if entries_len(&entries, first) > SPILL_INLINE_MAX {
            let file = spill_file(&entries);
            let spill_ref = file_reference(&file);
            files.insert(spill_ref, file);
            Entries::Spilled {
                count: entries.len() as u64,
                spill_ref,
            }
        } else {
            Entries::Inline(entries)
        };
        let h = ethswarm_verify::addr::read::address_hash(&address);
        let fp = fingerprint(&h);
        let rec = AddressRecord { fp, entries };
        total += rec.encoded_len(first);
        records.push((h, address, rec));
    }
    let buckets = u32::try_from(total.div_ceil(BUCKET_TARGET).max(1))?;
    records.sort_by_key(|(h, a, rec)| (bucket_of(h, buckets), rec.fp, *a));
    let mut grouped = vec![Vec::new(); buckets as usize];
    for (h, _, rec) in records {
        grouped[bucket_of(&h, buckets) as usize].push(rec);
    }
    let mut socs = Vec::with_capacity(grouped.len());
    for (k, records) in (0..).zip(grouped) {
        let mut b = Bucket {
            roles: TIP_ROLES,
            level,
            last,
            bucket: k,
            body: BucketBody::Inline(records),
        };
        let mut payload = b.encode()?;
        if payload.len() > PAGE_SIZE
            && let BucketBody::Inline(records) = &b.body
        {
            let file = bucket_pages_file(records, first);
            let pages_ref = file_reference(&file);
            b.body = BucketBody::Paged {
                count: u32::try_from(records.len())?,
                pages: u32::try_from(file.len().div_ceil(PAGE_SIZE))?,
                pages_ref,
            };
            files.insert(pages_ref, file);
            payload = b.encode()?;
        }
        socs.push(Object::Soc {
            identifier: bucket_id(chain_id, TIP_ROLES, level, hash, k),
            payload,
        });
    }
    Ok(Built {
        buckets,
        objects: files
            .into_iter()
            .map(|(reference, data)| Object::File { reference, data })
            .chain(socs)
            .collect(),
    })
}

/// A piece published.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Done {
    /// Its last block.
    last: u64,
    /// The hash of the block before its first one.
    below: B256,
    buckets: u32,
}

/// What the publisher knows of the pieces published, by the hash of their last block. Part of
/// `head`'s state. Losing it costs work, never a second version of a record: a piece built
/// again is the same, and an anchor is only written with everything it names.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Published {
    #[serde(default)]
    blocks: BTreeMap<B256, Done>,
    #[serde(default)]
    groups: BTreeMap<B256, Done>,
    /// The batch they are stamped with.
    #[serde(default)]
    batch: Option<B256>,
    /// No block is read before this, after one was not to be had.
    #[serde(skip)]
    quiet: Option<Instant>,
    /// The blocks of a piece whose reads were not finished: kept for the next try.
    #[serde(skip)]
    open: Option<(u64, u64)>,
    /// Blocks read, by hash; not saved.
    #[serde(skip)]
    read: BTreeMap<B256, Indexed>,
}

/// Where a missing block is read, and where objects go.
pub trait Io {
    /// The block `number` with hash `hash`, or `None` where the node has no such block or the
    /// time for reads is used up: a short pause. An error keeps the publisher off the node for
    /// longer.
    async fn read(&self, number: u64, hash: B256) -> Result<Option<Indexed>>;
    /// Publishes `objects`, and returns once all are stored.
    async fn put(&self, objects: Vec<Object>) -> Result<()>;
}

/// Why [`Published::block`] stopped.
enum Stop {
    /// An object could not be put: the caller tries the block again.
    Put(anyhow::Error),
    /// This block gets no anchor (yet).
    Skip(anyhow::Error),
    /// The same, while the node is left alone: the reason is logged once.
    Wait,
}

impl Published {
    /// From now on the pieces are stamped with `batch`. Those on another one end with it,
    /// maybe before the anchors that would name them: they are published again.
    pub fn use_batch(&mut self, batch: B256) {
        if self.batch != Some(batch) {
            self.blocks.clear();
            self.groups.clear();
            self.batch = Some(batch);
        }
    }

    /// Publishes the pieces that end at block `b` (hash `hash`), those below it that its
    /// anchor needs and nothing has published yet ([`BACKFILL`] groups at most), and then its
    /// anchor. `false`: no anchor, as something it names is not there yet. An error only for
    /// a failed put: whatever else goes wrong leaves the block without an anchor, with a
    /// warning, and never holds up the head.
    pub async fn block(
        &mut self,
        io: &impl Io,
        chain_id: u64,
        hash: B256,
        b: Indexed,
    ) -> Result<bool> {
        let number = b.number;
        self.read.insert(hash, b);
        let done = self.publish(io, chain_id, number, hash).await;
        let open = self.open;
        self.read.retain(|_, b| {
            b.number + KEEP > number || open.is_some_and(|(a, z)| (a..=z).contains(&b.number))
        });
        self.blocks.retain(|_, p| p.last + KEEP > number);
        self.groups.retain(|_, p| p.last + REMEMBER > number);
        match done {
            Ok(anchored) => Ok(anchored),
            Err(Stop::Put(e)) => Err(e.context(format!("the tip index of block {number}"))),
            Err(Stop::Wait) => {
                tracing::debug!("head: block {number} gets no tip index anchor yet");
                Ok(false)
            }
            Err(Stop::Skip(e)) => {
                tracing::warn!("head: block {number} gets no tip index anchor: {e:#}");
                Ok(false)
            }
        }
    }

    async fn publish(
        &mut self,
        io: &impl Io,
        chain_id: u64,
        number: u64,
        hash: B256,
    ) -> std::result::Result<bool, Stop> {
        let (groups, blocks) = shape(number);
        let (mut n, mut h) = (number, hash);
        let mut named_blocks = Vec::new();
        for _ in 0..blocks {
            if !self.blocks.contains_key(&h) {
                self.piece(io, chain_id, BLOCK_LEVEL, n, h).await?;
            }
            let p = &self.blocks[&h];
            named_blocks.push(Named {
                hash: h,
                buckets: p.buckets,
            });
            h = p.below;
            // Below block 0 nothing is read: `groups` is 0 then.
            n = n.wrapping_sub(1);
        }
        let mut named_groups = Vec::new();
        let mut built = 0;
        for i in 0..groups {
            if !self.groups.contains_key(&h) {
                // The group that ends at this block is always built; older ones a few at a time.
                if i > 0 || blocks > 0 {
                    if built == BACKFILL {
                        tracing::info!(
                            block = number,
                            groups = i,
                            of = groups,
                            "head: the tip index is being filled below the head"
                        );
                        return Ok(false);
                    }
                    built += 1;
                }
                self.piece(io, chain_id, GROUP_LEVEL, n, h).await?;
            }
            let p = &self.groups[&h];
            named_groups.push(Named {
                hash: h,
                buckets: p.buckets,
            });
            h = p.below;
            n = n.wrapping_sub(GROUP_BLOCKS);
        }
        named_blocks.reverse();
        named_groups.reverse();
        let anchor = Anchor {
            roles: TIP_ROLES,
            block: number,
            below: if first_covered(number) == 0 {
                B256::ZERO
            } else {
                h
            },
            groups: named_groups,
            blocks: named_blocks,
        };
        let payload = anchor.encode().map_err(Stop::Skip)?;
        // Alone, after everything it names is stored.
        io.put(vec![Object::Soc {
            identifier: anchor_id(chain_id, TIP_ROLES, &hash),
            payload,
        }])
        .await
        .map_err(Stop::Put)?;
        Ok(true)
    }

    /// Builds and puts the piece of `level` that ends at block `last`, hash `hash`.
    async fn piece(
        &mut self,
        io: &impl Io,
        chain_id: u64,
        level: u8,
        last: u64,
        hash: B256,
    ) -> std::result::Result<(), Stop> {
        let first = first_of(level, last).map_err(Stop::Skip)?;
        let mut hashes = Vec::new();
        let mut h = hash;
        for n in (first..=last).rev() {
            let b = match self.read.entry(h) {
                btree_map::Entry::Occupied(e) => e.into_mut(),
                btree_map::Entry::Vacant(e) => {
                    if self.quiet.is_some_and(|t| Instant::now() < t) {
                        return Err(Stop::Wait);
                    }
                    self.open = Some((first, last));
                    match io.read(n, h).await {
                        Ok(Some(b)) => e.insert(b),
                        Ok(None) => {
                            self.quiet = Some(Instant::now() + PAUSE);
                            // As designed while a slow node fills the index: no warning (a block the
                            // node does not have is the reader's to warn of).
                            tracing::info!(
                                "head: the tip index waits for block {n} {h}, not read yet"
                            );
                            return Err(Stop::Wait);
                        }
                        Err(why) => {
                            self.quiet = Some(Instant::now() + QUIET);
                            return Err(Stop::Skip(why));
                        }
                    }
                }
            };
            let parent = b.parent;
            hashes.push(h);
            h = parent;
        }
        let all = hashes.iter().flat_map(|h| &self.read[h].appearances);
        let built = build(chain_id, level, last, &hash, all).map_err(Stop::Skip)?;
        io.put(built.objects).await.map_err(Stop::Put)?;
        let done = Done {
            last,
            below: h,
            buckets: built.buckets,
        };
        if self.open == Some((first, last)) {
            self.open = None;
        }
        if level == BLOCK_LEVEL {
            self.blocks.insert(hash, done);
        } else {
            self.groups.insert(hash, done);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::detect::role;
    use super::*;
    use alloy::primitives::{Address, keccak256};
    use ethswarm_verify::addr::read::BucketHit;

    /// A group with an address spilled to a file of several pages and a paged bucket, read
    /// back by the reader's functions.
    #[test]
    fn a_spilled_address_and_a_paged_bucket_read_back() {
        let hash = B256::repeat_byte(9);
        let app = |block, slot, address| Appearance {
            block,
            slot,
            address,
            roles: role::TO,
        };
        let busy = Address::repeat_byte(0xb5);
        let mut apps: Vec<_> = (0..3000)
            .map(|i| app(1000 + i / 400, (i % 400) as u32 + 1, busy))
            .collect();
        // As many addresses as fill one bucket past a chunk, by their hash: of any bucket
        // count up to 16, bucket 0.
        let many: Vec<Address> = (0..20_000u64)
            .map(|i| Address::from_word(keccak256(i.to_be_bytes())))
            .filter(|a| keccak256(a)[0] < 8)
            .take(420)
            .collect();
        assert_eq!(many.len(), 420);
        apps.extend(many.iter().map(|a| app(1003, 7, *a)));
        let built = build(1, GROUP_LEVEL, 1007, &hash, &apps).unwrap();
        let piece = Piece {
            level: GROUP_LEVEL,
            last: 1007,
            hash,
            buckets: built.buckets,
        };
        let file = |r: &B256| {
            built.objects.iter().find_map(|o| match o {
                Object::File { reference, data } if reference == r => Some(data),
                _ => None,
            })
        };
        let read = |a: &Address| {
            let id = bucket_id(1, TIP_ROLES, GROUP_LEVEL, &hash, bucket(&piece, a));
            let payload = built.objects.iter().find_map(|o| match o {
                Object::Soc {
                    identifier,
                    payload,
                } if *identifier == id => Some(payload),
                _ => None,
            });
            match bucket_records(payload.unwrap(), TIP_ROLES, &piece, a).unwrap() {
                BucketHit::Records(r) => (r, false),
                BucketHit::Paged {
                    count,
                    pages,
                    pages_ref,
                } => (
                    paged_records(
                        TIP_ROLES,
                        &piece,
                        file(&pages_ref).unwrap(),
                        count,
                        pages,
                        a,
                    )
                    .unwrap(),
                    true,
                ),
            }
        };
        let (records, _) = read(&busy);
        let Entries::Spilled { count, spill_ref } = records[0].entries else {
            panic!("busy is spilled")
        };
        let spill = file(&spill_ref).unwrap();
        assert!(spill.len() > PAGE_SIZE);
        let entries = spilled(TIP_ROLES, &piece, spill, count).unwrap();
        assert_eq!(entries.len(), 3000);
        assert_eq!((entries[401].block, entries[401].slot), (1001, 2));
        let mut paged = 0;
        for a in &many {
            let (records, p) = read(a);
            paged += p as usize;
            let want = Entry {
                block: 1003,
                slot: 7,
                roles: role::TO,
            };
            assert_eq!(records[0].entries, Entries::Inline(vec![want]));
        }
        assert_eq!(paged, 420);
    }

    #[test]
    fn another_batch_starts_without_the_pieces_of_the_last() {
        let (a, b) = (B256::repeat_byte(1), B256::repeat_byte(2));
        let mut p = Published::default();
        p.use_batch(a);
        let done = Done {
            last: 7,
            below: B256::ZERO,
            buckets: 1,
        };
        p.groups.insert(a, done);
        p.use_batch(a);
        assert_eq!(p.groups.len(), 1);
        p.use_batch(b);
        assert!(p.groups.is_empty());
    }

    /// A node that answers `.0` more blocks, then has no time.
    struct Slow(std::sync::Mutex<usize>);

    fn numbered(n: u64) -> (B256, Indexed) {
        let hash = |n| B256::from(alloy::primitives::U256::from(n));
        let b = Indexed {
            number: n,
            parent: hash(n - 1),
            appearances: vec![],
        };
        (hash(n), b)
    }

    impl Io for Slow {
        async fn read(&self, n: u64, _: B256) -> Result<Option<Indexed>> {
            let mut left = self.0.lock().unwrap();
            if *left == 0 {
                return Ok(None);
            }
            *left -= 1;
            Ok(Some(numbered(n).1))
        }
        async fn put(&self, _: Vec<Object>) -> Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_group_read_in_part_goes_on_where_it_stopped() {
        let io = Slow(Default::default());
        let mut p = Published::default();
        // Three reads a block: a group below the head takes three blocks, once the first
        // four groups are there, far below what is kept of the head.
        for n in 1000..1060 {
            *io.0.lock().unwrap() = 3;
            p.quiet = None;
            let (hash, b) = numbered(n);
            assert!(!p.block(&io, 1, hash, b).await.unwrap());
        }
        // The groups that end at 1007 to 1055, and 60 x 3 blocks below in groups of 8.
        assert_eq!(p.groups.len(), 7 + 60 * 3 / 8);
    }

    #[tokio::test]
    async fn a_group_read_in_part_outlives_the_pause() {
        let io = Slow(std::sync::Mutex::new(6));
        let mut p = Published::default();
        let (hash, b) = numbered(1007);
        // The group that ends at the head, whose other seven blocks are read: six of them.
        assert!(!p.block(&io, 1, hash, b).await.unwrap());
        let kept = |p: &Published| (1001..=1006).all(|n| p.read.contains_key(&numbered(n).0));
        for n in 1008..1100 {
            let (hash, b) = numbered(n);
            p.quiet = Some(Instant::now() + QUIET);
            assert!(!p.block(&io, 1, hash, b).await.unwrap());
            if n < 1015 {
                assert!(kept(&p));
            }
        }
        assert!(
            kept(&p),
            "far below the head, and other pieces published since"
        );
    }

    /// A node that answers no block.
    #[derive(Default)]
    struct Down(std::sync::Mutex<(usize, usize)>);

    impl Io for Down {
        async fn read(&self, _: u64, _: B256) -> Result<Option<Indexed>> {
            self.0.lock().unwrap().0 += 1;
            anyhow::bail!("down")
        }
        async fn put(&self, objects: Vec<Object>) -> Result<()> {
            self.0.lock().unwrap().1 += objects.len();
            Ok(())
        }
    }

    #[tokio::test]
    async fn after_a_failed_read_the_node_is_left_alone_for_a_while() {
        let io = Down::default();
        let mut p = Published::default();
        for n in 1000..1003u64 {
            let (hash, b) = numbered(n);
            assert!(!p.block(&io, 1, hash, b).await.unwrap());
        }
        let (reads, puts) = *io.0.lock().unwrap();
        assert_eq!(reads, 1);
        assert!(puts >= 3, "each block's own piece is published: {puts}");
        p.quiet = None;
        let (hash, b) = numbered(1003);
        p.block(&io, 1, hash, b).await.unwrap();
        assert_eq!(io.0.lock().unwrap().0, 2);
    }
}
