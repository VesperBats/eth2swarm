//! The working copy over a synthetic base: blocks applied one by one must rebuild the
//! synthetic state roots, and the slices and versions built from their diffs must read back
//! every account through the version reader.

use super::sidecar::{self, Sidecar};
use super::work::{BlockDiff, Buckets, Refs, Stored, View, cover, range_changes};
use alloy::primitives::{B256, U256, keccak256};
use anyhow::{Result, anyhow};
use ethswarm_verify::state1::account::{Account, EMPTY_CODE, EMPTY_ROOT};
use ethswarm_verify::state1::build::{Entry, bucket, group_ref, ref_bytes};
use ethswarm_verify::state1::records::{Crown, Cut, crown_nibbles};
use ethswarm_verify::state1::slice::{self, Rules};
use ethswarm_verify::state1::testkit::{self, Upper, filler, keys_under, upper};
use ethswarm_verify::state1::versions::{self, CoverEntry, Version};
use ethswarm_verify::state1::vread::OpenVersion;
use std::collections::{BTreeMap, BTreeSet, HashMap};

const CHAIN: u64 = 1;
const S: u64 = 96;

pub(super) struct MemBuckets(pub(super) BTreeMap<u32, Vec<Entry>>);

impl Buckets for MemBuckets {
    fn get(&self, b: u32) -> Result<Vec<Entry>> {
        Ok(self.0.get(&b).cloned().unwrap_or_default())
    }
}

/// The synthetic base's references: computed on the buckets' paths, testkit's fillers
/// everywhere else.
pub(super) struct MemRefs(pub(super) HashMap<(u8, u32), B256>);

impl Refs for MemRefs {
    fn get(&self, depth: u8, pos: u32) -> Result<B256> {
        if let Some(h) = self.0.get(&(depth, pos)) {
            return Ok(*h);
        }
        Ok(match depth {
            2 => filler("c", &[], pos as usize),
            3..=6 => {
                let parent: Vec<u8> = (1..depth)
                    .rev()
                    .map(|i| ((pos >> (4 * i)) & 0xf) as u8)
                    .collect();
                filler("g", &parent, (pos & 0xf) as usize)
            }
            _ => return Err(anyhow!("no reference at depth {depth}, {pos}")),
        })
    }
}

pub(super) fn mem_refs(up: &Upper) -> MemRefs {
    let mut m = HashMap::new();
    for (p, g) in &up.groups {
        let parent = p.iter().fold(0u32, |a, n| (a << 4) | *n as u32);
        for (i, h) in g.iter().enumerate() {
            m.insert((p.len() as u8 + 1, (parent << 4) | i as u32), *h);
        }
    }
    for (i, h) in up.crown.iter().enumerate() {
        m.insert((2, i as u32), *h);
    }
    for n in 0..16 {
        m.insert(
            (1, n),
            group_ref(
                up.crown[16 * n as usize..16 * n as usize + 16]
                    .try_into()
                    .unwrap(),
            )
            .unwrap(),
        );
    }
    MemRefs(m)
}

pub(super) fn account(i: u64) -> Account {
    let contract = i.is_multiple_of(3);
    Account {
        nonce: i % 11,
        balance: U256::from(i) * U256::from(10u64).pow(U256::from(16u64)),
        storage_root: if contract {
            keccak256(i.to_be_bytes())
        } else {
            EMPTY_ROOT
        },
        code_hash: if contract {
            keccak256((i + 7).to_be_bytes())
        } else {
            EMPTY_CODE
        },
    }
}

pub(super) fn hash(n: u64) -> B256 {
    keccak256(format!("block {n}"))
}

pub(super) fn prefix_of(k: &B256) -> u32 {
    u32::from_be_bytes(k[..4].try_into().unwrap()) >> 9
}

/// The synthetic root of a state with these bucket prefixes.
pub(super) fn root_of(state: &BTreeMap<B256, Account>, prefixes: &BTreeSet<u32>) -> B256 {
    let mut by: BTreeMap<u32, Vec<Entry>> = prefixes.iter().map(|p| (*p, vec![])).collect();
    for (k, a) in state {
        by.get_mut(&prefix_of(k)).unwrap().push((*k, a.clone()));
    }
    let tops = by
        .into_iter()
        .map(|(p, a)| {
            let b = bucket(CHAIN, S, Cut::Mainnet, p, &a).unwrap();
            (
                p,
                [
                    ref_bytes(&b.tops[0]).unwrap(),
                    ref_bytes(&b.tops[1]).unwrap(),
                ],
            )
        })
        .collect();
    upper(&tops, &[]).root
}

#[test]
fn blocks_applied_to_the_working_copy_read_back_at_every_version() {
    let a = keccak256(b"a");
    let big = keccak256(b"big");
    let ka = keys_under(&a, 23, 12, 1);
    let kb = keys_under(&big, 23, 110, 2);
    let fresh = keys_under(&keccak256(b"fresh"), 23, 3, 3);
    let s0: BTreeMap<B256, Account> = ka
        .iter()
        .chain(&kb)
        .enumerate()
        .map(|(i, k)| (*k, account(i as u64)))
        .collect();
    let steps: Vec<Vec<(B256, Option<Account>)>> = vec![
        vec![(ka[0], Some(account(900)))],
        vec![(kb[3], None), (fresh[0], Some(account(901)))],
        vec![(ka[0], Some(account(0)))],
        kb.iter().skip(30).map(|k| (*k, None)).collect(),
        vec![(fresh[1], Some(account(902))), (ka[5], None)],
        vec![],
    ];
    let mut states = vec![s0.clone()];
    for c in &steps {
        let mut s = states.last().unwrap().clone();
        for (k, v) in c {
            match v {
                Some(v) => s.insert(*k, v.clone()),
                None => s.remove(k),
            };
        }
        states.push(s);
    }
    let prefixes: BTreeSet<u32> = states
        .iter()
        .flat_map(|s| s.keys().map(prefix_of))
        .collect();
    let empty: Vec<u32> = prefixes
        .iter()
        .copied()
        .filter(|p| !s0.keys().any(|k| prefix_of(k) == *p))
        .collect();
    let base_accounts: Vec<Entry> = s0.clone().into_iter().collect();
    let base = testkit::mainnet(CHAIN, S, hash(S), &base_accounts, &empty, &[]);
    let mut by: BTreeMap<u32, Vec<Entry>> = BTreeMap::new();
    for (k, a) in &s0 {
        by.entry(prefix_of(k)).or_default().push((*k, a.clone()));
    }
    // The base's references, as testkit computed them for its records.
    let tops = prefixes
        .iter()
        .map(|p| {
            let b = bucket(CHAIN, S, Cut::Mainnet, *p, by.get(p).map_or(&[][..], |v| v)).unwrap();
            (
                *p,
                [
                    ref_bytes(&b.tops[0]).unwrap(),
                    ref_bytes(&b.tops[1]).unwrap(),
                ],
            )
        })
        .collect();
    let up = upper(&tops, &[]);
    assert_eq!(up.root, base.root);
    let (buckets, refs) = (MemBuckets(by), mem_refs(&up));

    let sides = std::env::temp_dir().join(format!("state1-sidecars-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&sides);
    std::fs::create_dir_all(&sides).unwrap();
    let mut diffs: Vec<BlockDiff> = Vec::new();
    let mut records = base.records.clone();
    let mut stored = Stored::new();
    let mut m: BTreeMap<(u8, u64), [u32; 5]> = BTreeMap::new();
    for (i, c) in steps.iter().enumerate() {
        let n = S + 1 + i as u64;
        let root = root_of(&states[i + 1], &prefixes);
        let view = View {
            cut: Cut::Mainnet,
            buckets: &buckets,
            refs: &refs,
            above: &diffs,
            index: None,
        };
        let d = view.apply(n, hash(n), hash(n - 1), root, c).unwrap();
        // A wrong state root is refused.
        assert!(view.apply(n, hash(n), hash(n - 1), B256::ZERO, c).is_err());
        diffs.push(d);
        // Every aligned slice that ends at n.
        for level in 0..=3u8 {
            let len = 1u64 << level;
            if !n.is_multiple_of(len) || n - len < S {
                continue;
            }
            let range: Vec<&BlockDiff> = diffs
                .iter()
                .filter(|d| d.number > n - len && d.number <= n)
                .collect();
            let (bc, hc) = range_changes(&range);
            let built = slice::build(
                CHAIN,
                Cut::Mainnet,
                level,
                &hash(n),
                Rules::at(0, Some(0), Some(0)),
                &bc,
                &hc,
            )
            .unwrap();
            // The same slice merged from its halves' sidecars and the state at n, streamed,
            // and its own sidecar: byte for byte what the blocks give.
            let side = |l: u8, last: u64| sides.join(format!("{l}-{last}"));
            if level == 0 {
                sidecar::of_diffs(&side(0, n), &range).unwrap();
            } else {
                let older = Sidecar::open(&side(level - 1, n - len / 2), &|| Ok(())).unwrap();
                let newer = Sidecar::open(&side(level - 1, n), &|| Ok(())).unwrap();
                let end = View {
                    cut: Cut::Mainnet,
                    buckets: &buckets,
                    refs: &refs,
                    above: &diffs,
                    index: None,
                };
                let hashes = sidecar::merged_hashes(&older, &newer, &end).unwrap();
                let mut merged = Vec::new();
                let m = slice::build_streamed(
                    CHAIN,
                    Cut::Mainnet,
                    level,
                    &hash(n),
                    Rules::at(0, Some(0), Some(0)),
                    &mut || Ok(Box::new(sidecar::merged_buckets(&older, &newer, &end))),
                    &hashes,
                    &mut |id, rec| {
                        merged.push((id, rec));
                        Ok(())
                    },
                )
                .unwrap();
                assert_eq!(m, built.m);
                let mut want = built.records.clone();
                want.sort();
                merged.sort();
                assert_eq!(merged, want, "level {level} at {n}");
                sidecar::write_merged(&side(level, n), &older, &newer, &end, &end).unwrap();
                sidecar::of_diffs(&sides.join("check"), &range).unwrap();
                assert_eq!(
                    std::fs::read(side(level, n)).unwrap(),
                    std::fs::read(sides.join("check")).unwrap()
                );
            }
            records.extend(built.records);
            stored.insert((level, n));
            m.insert((level, n), built.m);
        }
        let view = View {
            cut: Cut::Mainnet,
            buckets: &buckets,
            refs: &refs,
            above: &diffs,
            index: None,
        };
        let crown = view.crown().unwrap();
        for part in 0..3u8 {
            let r = crown_nibbles(part);
            records.insert(
                versions::id::crown(CHAIN, &root, part),
                Crown {
                    part,
                    refs: crown[16 * r.start..16 * r.end].to_vec(),
                }
                .encode()
                .unwrap(),
            );
        }
        let cov = cover(S, n, &stored).unwrap();
        let v = Version {
            generation_start: S,
            generation_bits: 18,
            cut: Cut::Mainnet,
            cover: cov
                .iter()
                .map(|(l, last)| CoverEntry {
                    level: *l,
                    last: *last,
                    hash: hash(*last),
                    m: m[&(*l, *last)],
                })
                .collect(),
        };
        records.insert(versions::id::version(CHAIN, &root), v.encode().unwrap());
        let mut fetch = |id: B256| {
            records
                .get(&id)
                .cloned()
                .ok_or_else(|| anyhow!("no record {id}"))
        };
        let ov = OpenVersion::open(CHAIN, root, &mut fetch).unwrap();
        for k in ka.iter().chain(&kb).chain(&fresh).step_by(3) {
            assert_eq!(
                ov.account(k, &mut fetch).unwrap().as_ref(),
                states[i + 1].get(k),
                "{k} at {n}"
            );
        }
    }
    let _ = std::fs::remove_dir_all(&sides);
}
