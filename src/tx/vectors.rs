//! Reader conformance vectors for tx1: slices built by the slice builder at the edges of the
//! format (an empty slice, a bucket of exactly one chunk inline and one byte over, which is
//! paged, a pages file of several pages whose first page is filled to its last byte, two
//! hashes sharing a fingerprint, a hash at two places, a slice of an index that starts inside
//! it, a slice at mainnet height with deltas of three and four bytes, and an ordinary slice
//! of several buckets), written to `testdata/tx1-reader-vectors.txt` for independent readers
//! (the wasm verifier of the explorer) to decode and compare. Everything the file states is
//! read back from the bytes it lists with this crate's decoders before it is written, and the
//! test fails when the builder's output changes: a change of the format then shows up as a
//! diff of that file. Regenerate with `ETH2SWARM_WRITE_VECTORS=1 cargo test --locked
//! tx::vectors`.

use std::fmt::Write as _;

use alloy::hex;
use alloy::primitives::{B256, keccak256};

use super::build::{BuiltSlice, build_slice};
use super::layout::{TxBucketBody, TxBucketRecord, TxRecord, TxSliceRecord, decode_page};
use super::lookup::{bucket, find};
use crate::addr::layout::{PAGE_SIZE, first_block, held_first_block};
use crate::addr::slice::SliceId;
use crate::swarm::file::file_reference;

const PATH: &str = "testdata/tx1-reader-vectors.txt";

/// What a case is the edge of, checked after it is built.
enum Edge {
    None,
    /// Bucket 0 is exactly this many bytes inline (paged above [`PAGE_SIZE`]), its pages
    /// file this many pages if paged.
    Bucket(usize, usize),
    /// Bucket 0 is paged, its first page filled to the last byte, in this many pages.
    PageFull(usize),
    /// This many buckets at least.
    Buckets(u32),
}

struct Case {
    name: &'static str,
    about: &'static str,
    slice: SliceId,
    first_unit: u64,
    txs: Vec<(B256, u64, u32)>,
    /// Hashes the slice does not hold.
    absent: Vec<B256>,
    edge: Edge,
}

/// A hash in bucket 0 for any bucket count (`t[0..4]` zero) with fingerprint `fp`.
fn low(fp: u64, tail: u8) -> B256 {
    let mut t = [0u8; 32];
    t[4..12].copy_from_slice(&fp.to_be_bytes());
    t[12..].fill(tail);
    B256::from(t)
}

/// `n10` records of 10 bytes and `n11` of 11 at level 0 (deltas below 64, positions below
/// 128, and from 128 for the 11-byte ones), all in bucket 0, fingerprints ascending.
fn sized(base: u64, n10: u32, n11: u32) -> Vec<(B256, u64, u32)> {
    (0..n10 + n11)
        .map(|i| {
            let (block, position) = if i < n10 {
                (base + (i % 64) as u64, i / 64)
            } else {
                (base + (i % 64) as u64, 128 + i)
            };
            (low(i as u64 + 1, 0x11), block, position)
        })
        .collect()
}

fn cases() -> Vec<Case> {
    let mut out = Vec::new();
    out.push(Case {
        name: "empty",
        about: "a slice without transactions: one empty bucket",
        slice: (0, 5),
        first_unit: 0,
        txs: vec![],
        absent: vec![keccak256(b"absent-empty")],
        edge: Edge::Bucket(TxBucketRecord::INLINE_HEADER, 0),
    });
    let base = first_block(0, 3);
    out.push(Case {
        name: "bucket-4096",
        about: "a bucket of exactly 4096 bytes inline (19 + 400 · 10 + 7 · 11)",
        slice: (0, 3),
        first_unit: 0,
        txs: sized(base, 400, 7),
        absent: vec![low(0xdead, 0x11)],
        edge: Edge::Bucket(PAGE_SIZE, 0),
    });
    let base = first_block(0, 4);
    out.push(Case {
        name: "bucket-4097",
        about: "a bucket of 4097 bytes, paged, in one page (19 + 399 · 10 + 8 · 11)",
        slice: (0, 4),
        first_unit: 0,
        txs: sized(base, 399, 8),
        absent: vec![low(0xdead, 0x11)],
        edge: Edge::Bucket(PAGE_SIZE + 1, 1),
    });
    let base = first_block(0, 6);
    out.push(Case {
        name: "page-full",
        about: "a paged bucket whose first page is filled to its last byte (2 + 405 · 10 + 4 · 11), \
                three pages; one fingerprint ends page 0 and starts page 1",
        slice: (0, 6),
        first_unit: 0,
        // 405 + 4 fill page 0; the rest are 11 bytes too and fill the next pages greedily.
        // Record 409, the first of page 1, takes record 408's fingerprint (another hash): a
        // run of one fingerprint across a page boundary.
        txs: {
            let mut t = sized(base, 405, 4 + 600);
            t[409].0 = low(409, 0x22);
            t
        },
        absent: vec![low(0xdead, 0x11)],
        edge: Edge::PageFull(3),
    });
    let base = first_block(0, 7);
    out.push(Case {
        name: "fingerprint",
        about: "two hashes with one fingerprint in one bucket: each lookup gives both candidates",
        slice: (0, 7),
        first_unit: 0,
        txs: vec![
            (low(42, 0xaa), base + 3, 1),
            (low(42, 0xbb), base + 9, 0),
            (low(43, 0xaa), base + 9, 1),
        ],
        absent: vec![low(41, 0xaa)],
        edge: Edge::None,
    });
    let base = first_block(0, 8);
    out.push(Case {
        name: "duplicate",
        about: "one hash at two places: both are candidates",
        slice: (0, 8),
        first_unit: 0,
        txs: vec![(low(7, 0x77), base + 1, 0), (low(7, 0x77), base + 50, 3)],
        absent: vec![low(8, 0x77)],
        edge: Edge::None,
    });
    let first = held_first_block(2, 1, 5);
    out.push(Case {
        name: "late-start",
        about: "slice (2, 1) of an index from unit 5: deltas count from block 320",
        slice: (2, 1),
        first_unit: 5,
        txs: (0..40u32)
            .map(|i| {
                (
                    keccak256(format!("late-{i}")),
                    first + (i * 4) as u64,
                    i % 3,
                )
            })
            .collect(),
        absent: vec![keccak256(b"absent-late")],
        edge: Edge::None,
    });
    let base = first_block(16, 5);
    out.push(Case {
        name: "mainnet-height",
        about: "slice (16, 5), blocks 20971520..=25165823: deltas of one to four bytes, \
                positions of one and two",
        slice: (16, 5),
        first_unit: 0,
        txs: [
            0u64, 127, 128, 16_383, 16_384, 2_097_151, 2_097_152, 4_194_303,
        ]
        .iter()
        .enumerate()
        .map(|(i, d)| {
            (
                keccak256(format!("height-{i}")),
                base + d,
                [0, 127, 128, 300][i % 4],
            )
        })
        .collect(),
        absent: vec![keccak256(b"absent-height")],
        edge: Edge::None,
    });
    let base = first_block(1, 9);
    out.push(Case {
        name: "spread",
        about: "an ordinary slice of 1,280 transactions over several buckets",
        slice: (1, 9),
        first_unit: 0,
        txs: (0..128u64)
            .flat_map(|b| {
                (0..10u32).map(move |p| (keccak256(format!("spread-{b}-{p}")), base + b, p))
            })
            .collect(),
        absent: vec![keccak256(b"absent-spread")],
        edge: Edge::Buckets(4),
    });
    out
}

/// The bucket's form for the line of a hash.
fn form(built: &BuiltSlice, t: &B256) -> &'static str {
    let k = bucket(&built.record, t) as usize;
    match TxBucketRecord::decode(&built.buckets[k], built.record.first_block)
        .unwrap()
        .body
    {
        TxBucketBody::Inline(_) => "inline",
        TxBucketBody::Paged { .. } => "paged",
    }
}

fn check_edge(case: &Case, built: &BuiltSlice) {
    let b0 = &built.buckets[0];
    let first = built.record.first_block;
    match case.edge {
        Edge::None => {}
        Edge::Buckets(n) => assert!(built.record.bucket_count >= n, "{}", case.name),
        Edge::Bucket(bytes, pages) => {
            let recs: Vec<TxRecord> = {
                let mut v: Vec<_> = case
                    .txs
                    .iter()
                    .map(|(t, b, p)| TxRecord {
                        fp: t[4..12].try_into().unwrap(),
                        block: *b,
                        position: *p,
                    })
                    .collect();
                v.sort();
                v
            };
            let inline = TxBucketRecord {
                level: case.slice.0,
                index: case.slice.1,
                bucket: 0,
                base: first,
                body: TxBucketBody::Inline(recs),
            }
            .encode();
            assert_eq!(inline.len(), bytes, "{}: inline size", case.name);
            match TxBucketRecord::decode(b0, first).unwrap().body {
                TxBucketBody::Inline(_) => assert_eq!(pages, 0, "{}: not paged", case.name),
                TxBucketBody::Paged { pages: p, .. } => {
                    assert_eq!(p as usize, pages, "{}", case.name)
                }
            }
        }
        Edge::PageFull(pages) => {
            let TxBucketBody::Paged {
                pages: p,
                pages_ref,
                ..
            } = TxBucketRecord::decode(b0, first).unwrap().body
            else {
                panic!("{}: not paged", case.name)
            };
            assert_eq!(p as usize, pages, "{}", case.name);
            let file = &built.files.iter().find(|(r, _)| *r == pages_ref).unwrap().1;
            // The first page's content ends at its last byte: decoding its records leaves
            // nothing, so it has no padding.
            let page = &file[..PAGE_SIZE];
            let count = u16::from_be_bytes([page[0], page[1]]) as usize;
            let mut rest = &page[2..];
            for _ in 0..count {
                TxRecord::decode(&mut rest, first, built.record.last_block()).unwrap();
            }
            assert!(rest.is_empty(), "{}: page 0 has padding", case.name);
            // The last record of page 0 and the first of page 1 share a fingerprint.
            let next = &file[PAGE_SIZE..2 * PAGE_SIZE];
            let last0 = decode_page(page, first, built.record.last_block()).unwrap();
            let first1 = decode_page(next, first, built.record.last_block()).unwrap();
            assert_eq!(last0.last().unwrap().fp, first1[0].fp, "{}", case.name);
        }
    }
}

fn render() -> String {
    let mut out = String::from(
        "# tx1 reader conformance vectors (eth2swarm src/tx/vectors.rs; format: docs/tx-index.md).\n\
         # Regenerate: ETH2SWARM_WRITE_VECTORS=1 cargo test --locked tx::vectors\n\
         # Every case is one slice. The payloads are those of the SOCs (not signed here); a\n\
         # file is listed with its Swarm reference. Everything listed was read back from these\n\
         # bytes by eth2swarm's decoders. The hashes are keys, not real transactions.\n\
         #   case <name> <what it covers>\n\
         #   slice <level> <index> <first unit of the index> <TxSliceRecord payload>\n\
         #   bucket <k> <TxBucketRecord payload>  (every bucket of the slice)\n\
         #   file <reference> <data>  (every pages file of the slice)\n\
         #   tx <hash> <bucket: inline|paged> <candidates block.position,…>\n\
         #   absent <hash>  (a hash the slice gives no candidate for)\n",
    );
    for case in cases() {
        let last_hash = keccak256(format!("last-{}", case.name));
        let built = build_slice(case.slice, case.first_unit, &case.txs, last_hash).unwrap();
        check_edge(&case, &built);
        let rec = TxSliceRecord::decode(&built.record.encode()).unwrap();
        assert_eq!(rec, built.record);
        assert_eq!(rec.transactions, case.txs.len() as u64);
        for (r, f) in &built.files {
            assert_eq!(file_reference(f), *r);
        }
        writeln!(out, "case {} {}", case.name, case.about).unwrap();
        writeln!(
            out,
            "slice {} {} {} {}",
            case.slice.0,
            case.slice.1,
            case.first_unit,
            hex::encode(built.record.encode())
        )
        .unwrap();
        for (k, b) in built.buckets.iter().enumerate() {
            writeln!(out, "bucket {k} {}", hex::encode(b)).unwrap();
        }
        for (r, f) in &built.files {
            writeln!(out, "file {} {}", hex::encode(r), hex::encode(f)).unwrap();
        }
        let mut hashes: Vec<B256> = case.txs.iter().map(|x| x.0).collect();
        hashes.sort();
        hashes.dedup();
        for t in &hashes {
            let mut got = find(&rec, &built.buckets, &built.files, t).unwrap();
            got.sort();
            // Every place of this hash, and of any hash sharing its fingerprint in its bucket.
            let mut want: Vec<(u64, u32)> = case
                .txs
                .iter()
                .filter(|(u, ..)| u[4..12] == t[4..12] && bucket(&rec, u) == bucket(&rec, t))
                .map(|(_, b, p)| (*b, *p))
                .collect();
            want.sort();
            assert_eq!(got, want, "{}: {t}", case.name);
            let list: Vec<String> = got.iter().map(|(b, p)| format!("{b}.{p}")).collect();
            writeln!(
                out,
                "tx {} {} {}",
                hex::encode(t),
                form(&built, t),
                list.join(",")
            )
            .unwrap();
        }
        for t in &case.absent {
            assert!(
                find(&rec, &built.buckets, &built.files, t)
                    .unwrap()
                    .is_empty()
            );
            writeln!(out, "absent {}", hex::encode(t)).unwrap();
        }
    }
    out
}

#[test]
fn reader_vectors_are_what_the_builder_writes() {
    let text = render();
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(PATH);
    if std::env::var("ETH2SWARM_WRITE_VECTORS").as_deref() == Ok("1") {
        std::fs::write(&path, &text).unwrap();
        return;
    }
    let stored = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        stored == text,
        "{PATH} differs from what the builder writes now: a format change? If intended, \
         regenerate it with ETH2SWARM_WRITE_VECTORS=1"
    );
}
