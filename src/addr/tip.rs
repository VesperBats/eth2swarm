//! Building addr1's tip index (`docs/address-index.md`, "Tip index (unfinalized blocks)"):
//! the pieces and anchors `ethswarm head` publishes for blocks not final yet. The records are
//! `ethswarm_verify::addr::tip`'s.

use std::collections::{BTreeMap, btree_map};

use alloy::primitives::B256;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

pub use ethswarm_verify::addr::tip::*;

use super::detect::Appearance;
use super::layout::{
    AddressRecord, BUCKET_TARGET, BucketBody, Entries, Entry, PAGE_SIZE, SPILL_INLINE_MAX,
    bucket_pages_file, entries_len, spill_file,
};
use super::slice::{bucket_of, fingerprint};
use crate::sink::Object;
use crate::swarm::file::file_reference;

/// The blocks below the newest one whose pieces the publisher remembers: what an anchor names,
/// with room for reorgs.
const REMEMBER: u64 = 2 * ANCHOR_GROUPS * GROUP_BLOCKS;

/// The blocks whose appearances are kept in memory: the open group, with room for reorgs.
const KEEP: u64 = 4 * GROUP_BLOCKS;

/// Groups built below the published ones per block, when an anchor's are not there yet (the
/// first run, or after a long stop): 8 blocks each to fetch, so that the head is not held up.
const BACKFILL: usize = 2;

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
    /// Blocks read, by hash; not saved.
    #[serde(skip)]
    read: BTreeMap<B256, Indexed>,
}

/// Where a missing block is read, and where objects go.
pub trait Io {
    /// The block `number` with hash `hash`, or `None` where the node has no such block.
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
}

impl Published {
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
        self.read.retain(|_, b| b.number + KEEP > number);
        for map in [&mut self.blocks, &mut self.groups] {
            map.retain(|_, p| p.last + REMEMBER > number);
        }
        match done {
            Ok(anchored) => Ok(anchored),
            Err(Stop::Put(e)) => Err(e.context(format!("the tip index of block {number}"))),
            Err(Stop::Skip(e)) => {
                tracing::warn!("head: block {number} gets no tip index: {e:#}");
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
                btree_map::Entry::Vacant(e) => e.insert(
                    io.read(n, h)
                        .await
                        .and_then(|b| b.with_context(|| format!("the node has no block {n} {h}")))
                        .map_err(Stop::Skip)?,
                ),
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
        if level == BLOCK_LEVEL {
            self.blocks.insert(hash, done);
        } else {
            self.groups.insert(hash, done);
        }
        Ok(())
    }
}
