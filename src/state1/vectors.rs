//! Reader conformance vectors for state1's base (issue 52, part 9): bases at the edges of
//! the format, written to `testdata/state1-reader-vectors.txt` for readers written
//! elsewhere (Myotis's is the first; nothing in this repository parses the file, and the
//! wasm verifier runs the same step API that writes it). The flat cut empty, with one
//! account and split; the mainnet cut with a small bucket, empty buckets (one in an all-zero
//! group), a split bucket, a split whose top node is an extension (and whose other half is
//! empty), a leaf-form node record below an extension, and a split whose one half is a
//! leaf node and whose other is a branch with empty slots; and reads that must fail, each
//! with one record changed: the root check catches some, a format check the others.
//!
//! The mainnet-cut bases are synthetic (docs/state1.md, *Testing the mainnet cut*): real
//! records on the tested paths, a filler for every other reference, so their state roots
//! are no real chain's. Every read the file states is run here through the step API
//! (`ethswarm_verify::state1::step`) before the file is written, which also records the
//! identifiers a read asks for, in order. The test fails when the builder's output changes:
//! a format change then shows up as a diff of that file. Regenerate with
//! `ETH2SWARM_WRITE_VECTORS=1 cargo test --locked state1::vectors`.

use std::collections::HashMap;
use std::fmt::Write as _;

use alloy::hex;
use alloy::primitives::{B256, U256, keccak256};
use anyhow::Result;
use ethswarm_verify::state1::account::{Account, EMPTY_CODE, EMPTY_ROOT};
use ethswarm_verify::state1::records::{
    Body, Bucket, Crown, Cut, Head, KIND_BUCKET, KIND_CROWN, KIND_NODE, KIND_PATH, NodeRec,
    PathRec, id,
};
use ethswarm_verify::state1::step::{Need, OpenBase, StateRead};
use ethswarm_verify::state1::testkit::{self, Synthetic, keys_under, six_nibbles};
use ethswarm_verify::state1::trie::{Node as TrieNode, nibbles};

const PATH: &str = "testdata/state1-reader-vectors.txt";
const CHAIN: u64 = 1;
const S: u64 = 21_000_000;

fn hash() -> B256 {
    B256::repeat_byte(0x5a)
}

fn account(i: u64) -> Account {
    let contract = i.is_multiple_of(5);
    Account {
        nonce: i % 7,
        balance: U256::from(i) * U256::from(10u64).pow(U256::from(15u64)),
        storage_root: if contract {
            keccak256(i.to_be_bytes())
        } else {
            EMPTY_ROOT
        },
        code_hash: if contract {
            keccak256([i.to_be_bytes(), [1; 8]].concat())
        } else {
            EMPTY_CODE
        },
    }
}

fn with_accounts(keys: &[B256], from: u64) -> Vec<(B256, Account)> {
    keys.iter()
        .enumerate()
        .map(|(i, k)| (*k, account(from + i as u64)))
        .collect()
}

/// A key in the bucket of `k` that is not `k`.
fn neighbour(k: &B256) -> B256 {
    let mut n = *k;
    n.0[31] ^= 0x01;
    n
}

fn bucket_of(k: &B256) -> u32 {
    u32::from_be_bytes(k[..4].try_into().unwrap()) >> 9
}

/// Which record a refused read has changed, and how.
#[derive(Clone, Copy, Debug)]
enum Tamper {
    /// The first account of the bucket record on the key's path gets one wei more.
    Bucket,
    /// The first account of the leaf-form node record on the key's path gets one wei more.
    Node,
    /// The depth-5 group of the key's path record: a slot off the key's path changes.
    Path,
    /// A crown reference off the key's path changes.
    Crown,
    /// The leaf node on the key's half of its split bucket: its account gets one wei more.
    TopLeaf,
    /// The head names the block after the origin's (a format check: `Base::open`).
    HeadBlock,
    /// The key's crown part says it is another part, its references unchanged.
    CrownPart,
    /// The key's path record says it is another prefix, its groups unchanged.
    PathPrefix,
    /// The key's bucket record says it is another bucket, its body unchanged (its accounts
    /// then lie outside the prefix it names).
    BucketPrefix,
}

struct Case {
    name: &'static str,
    about: &'static str,
    cut: Cut,
    base: Synthetic,
    /// Keys read: the account each holds, or none.
    reads: Vec<(B256, Option<Account>)>,
    /// Reads that must fail, each with one record changed.
    refused: Vec<(B256, Tamper)>,
}

/// Feeds a step what it asks for from `records`, noting each identifier.
fn drive<T>(
    next: &mut dyn FnMut() -> Result<Need<T>>,
    feed: &mut dyn FnMut(B256, Vec<u8>) -> Result<()>,
    records: &HashMap<B256, Vec<u8>>,
    asked: &mut Vec<B256>,
) -> Result<T> {
    loop {
        match next()? {
            Need::Record(id) => {
                asked.push(id);
                // An honest base holds every record a read asks for: a missing one is this
                // harness's mistake, never a refusal, so an `Err` always is the reader's.
                let p = records
                    .get(&id)
                    .cloned()
                    .unwrap_or_else(|| panic!("the base has no record {id}"));
                feed(id, p)?;
            }
            Need::Done(out) => return Ok(out),
        }
    }
}

/// A read of `key` over `records` through the step API: its answer and the identifiers it
/// asked for, in order.
fn read(
    records: &HashMap<B256, Vec<u8>>,
    root: B256,
    key: &B256,
) -> Result<(Option<Account>, Vec<B256>)> {
    let mut asked = Vec::new();
    let open = std::cell::RefCell::new(OpenBase::new(CHAIN));
    let base = drive(
        &mut || open.borrow().next(),
        &mut |id, p| open.borrow_mut().feed(id, p),
        records,
        &mut asked,
    )?;
    let st = std::cell::RefCell::new(StateRead::new(base, root, *key));
    let got = drive(
        &mut || st.borrow().next(),
        &mut |id, p| st.borrow_mut().feed(id, p),
        records,
        &mut asked,
    )?;
    Ok((got, asked))
}

/// The RLP of the depth-6 node on `key`'s half of its split mainnet-cut bucket, empty when
/// that half holds no key.
fn top_node_rlp(base: &Synthetic, key: &B256) -> Vec<u8> {
    let b = bucket_of(key);
    let rec = Bucket::decode(&base.records[&id::bucket(CHAIN, S, b)], Cut::Mainnet).unwrap();
    let Body::Nodes(tops) = rec.body else {
        panic!("bucket {b} is not split")
    };
    tops[(nibbles(key)[5] & 1) as usize].clone()
}

/// The depth-6 node on `key`'s half of its split mainnet-cut bucket.
fn top_node(base: &Synthetic, key: &B256) -> TrieNode {
    TrieNode::decode(&top_node_rlp(base, key)).unwrap()
}

fn one_wei_more(accounts: &mut [(B256, Account)]) {
    accounts[0].1.balance += U256::from(1u64);
}

/// The record `t` changes for a read of `key`, among those the honest read asked for, and
/// its changed payload.
fn tamper(case: &Case, key: &B256, asked: &[B256], t: Tamper) -> (B256, Vec<u8>) {
    let recs = &case.base.records;
    let kind = |id: &B256| recs[id][4];
    let k = nibbles(key);
    let pick = |want: u8| -> B256 {
        *asked
            .iter()
            .rev()
            .find(|id| kind(id) == want)
            .unwrap_or_else(|| panic!("{}: no record of kind {want} asked", case.name))
    };
    match t {
        Tamper::Bucket => {
            let id = pick(KIND_BUCKET);
            let cut = case.cut;
            let mut b = Bucket::decode(&recs[&id], cut).unwrap();
            let Body::Leaves(a) = &mut b.body else {
                panic!("{}: the bucket is split", case.name)
            };
            one_wei_more(a);
            (id, b.encode(cut).unwrap())
        }
        Tamper::Node => {
            let id = pick(KIND_NODE);
            let mut n = NodeRec::decode(&recs[&id]).unwrap();
            let Body::Leaves(a) = &mut n.body else {
                panic!("{}: the node record holds a node", case.name)
            };
            one_wei_more(a);
            (id, n.encode().unwrap())
        }
        Tamper::Path => {
            let id = pick(KIND_PATH);
            let mut p = PathRec::decode(&recs[&id]).unwrap();
            let off = (k[5] as usize + 8) % 16; // not the key's slot, nor its pair's
            p.groups[3][off] = keccak256(p.groups[3][off]);
            (id, p.encode().unwrap())
        }
        Tamper::Crown => {
            // The part that does not hold the key's depth-1 nibble.
            let part = if k[0] / 6 == 0 { 1 } else { 0 };
            let id = *asked
                .iter()
                .find(|id| {
                    kind(id) == KIND_CROWN && Crown::decode(&recs[*id]).unwrap().part == part
                })
                .unwrap();
            let mut c = Crown::decode(&recs[&id]).unwrap();
            c.refs[0] = keccak256(c.refs[0]);
            (id, c.encode().unwrap())
        }
        Tamper::TopLeaf => {
            let id = pick(KIND_BUCKET);
            let mut b = Bucket::decode(&recs[&id], case.cut).unwrap();
            let Body::Nodes(tops) = &mut b.body else {
                panic!("{}: the bucket is not split", case.name)
            };
            let top = &mut tops[(k[5] & 1) as usize];
            let TrieNode::Leaf { path, value } = TrieNode::decode(top).unwrap() else {
                panic!("{}: the key's top node is not a leaf", case.name)
            };
            let mut a = Account::from_full(&value).unwrap();
            a.balance += U256::from(1u64);
            *top = ethswarm_verify::state1::trie::leaf_rlp(&path, &a.full_rlp());
            (id, b.encode(case.cut).unwrap())
        }
        Tamper::HeadBlock => {
            let id = id::head(CHAIN, &hash());
            let mut h = Head::decode(&recs[&id]).unwrap();
            h.block += 1;
            (id, h.encode().unwrap())
        }
        Tamper::CrownPart => {
            // The part that holds the key's nibble, relabelled as the other of parts 0 and 1,
            // which hold as many references (part 2 holds fewer).
            let part = k[0] / 6;
            assert!(
                part < 2,
                "{}: a CrownPart key's first nibble is below 12",
                case.name
            );
            let id = id::crown(CHAIN, S, part);
            let mut c = Crown::decode(&recs[&id]).unwrap();
            c.part = 1 - part;
            (id, c.encode().unwrap())
        }
        Tamper::PathPrefix => {
            let id = pick(KIND_PATH);
            let mut p = PathRec::decode(&recs[&id]).unwrap();
            p.prefix ^= 1;
            (id, p.encode().unwrap())
        }
        Tamper::BucketPrefix => {
            // Written by hand: the encoder refuses accounts outside the prefix. The prefix is
            // the u32 after the 5-byte header.
            let id = pick(KIND_BUCKET);
            let mut p = recs[&id].clone();
            p[8] ^= 1;
            (id, p)
        }
    }
}

fn cases() -> Vec<Case> {
    let mut out = Vec::new();

    let empty = testkit::flat(CHAIN, S, hash(), &[]);
    assert_eq!(empty.root, EMPTY_ROOT);
    out.push(Case {
        name: "flat-empty",
        cut: Cut::Flat,
        about: "the flat cut of an empty trie: the root is keccak256(0x80), every key absent",
        reads: vec![(keccak256(b"anyone"), None)],
        base: empty,
        refused: vec![],
    });

    let one = vec![(keccak256([0x42u8; 20]), account(5))];
    out.push(Case {
        name: "flat-one",
        cut: Cut::Flat,
        about: "the flat cut with one contract account; its key is keccak256 of 20 bytes 0x42",
        reads: vec![
            (one[0].0, Some(one[0].1.clone())),
            (neighbour(&one[0].0), None),
        ],
        base: testkit::flat(CHAIN, S, hash(), &one),
        refused: vec![(one[0].0, Tamper::Bucket)],
    });

    let many = with_accounts(&keys_under(&B256::ZERO, 0, 300, 307), 0);
    let base = testkit::flat(CHAIN, S, hash(), &many);
    assert_eq!(base.splits, 1);
    let mut reads: Vec<_> = many
        .iter()
        .step_by(50)
        .map(|(k, a)| (*k, Some(a.clone())))
        .collect();
    reads.push((neighbour(&many[0].0), None));
    out.push(Case {
        name: "flat-split",
        cut: Cut::Flat,
        about: "the flat cut with 300 accounts: the bucket holds the root, node records below",
        refused: vec![(many[0].0, Tamper::Node)],
        reads,
        base,
    });

    let a = keccak256(b"small bucket");
    let small = with_accounts(&keys_under(&a, 23, 5, 1), 0);
    let base = testkit::mainnet(CHAIN, S, hash(), &small, &[], &[]);
    assert_eq!(base.splits, 0);
    out.push(Case {
        name: "mainnet-small",
        cut: Cut::Mainnet,
        about: "the mainnet cut, a bucket of five accounts in the leaf form",
        reads: vec![
            (small[0].0, Some(small[0].1.clone())),
            (small[4].0, Some(small[4].1.clone())),
            (neighbour(&small[0].0), None),
        ],
        refused: vec![
            (small[0].0, Tamper::Bucket),
            (small[0].0, Tamper::Path),
            (small[0].0, Tamper::Crown),
            (small[0].0, Tamper::HeadBlock),
            (small[0].0, Tamper::CrownPart),
            (small[0].0, Tamper::PathPrefix),
            (small[0].0, Tamper::BucketPrefix),
        ],
        base,
    });

    let lonely = with_accounts(&keys_under(&keccak256(b"lonely"), 23, 3, 4), 0);
    let (e1, e2) = (keccak256(b"nobody here"), keccak256(b"nobody there"));
    let zero = six_nibbles(bucket_of(&e2))[..5].to_vec();
    let base = testkit::mainnet(
        CHAIN,
        S,
        hash(),
        &lonely,
        &[bucket_of(&e1), bucket_of(&e2)],
        &[zero],
    );
    out.push(Case {
        name: "mainnet-empty",
        cut: Cut::Mainnet,
        about: "empty buckets: one among random siblings, one whose depth-5 group is all zero",
        reads: vec![
            (e1, None),
            (e2, None),
            (lonely[0].0, Some(lonely[0].1.clone())),
        ],
        refused: vec![(e1, Tamper::Path), (e2, Tamper::Path), (e2, Tamper::Crown)],
        base,
    });

    let b = keccak256(b"split bucket");
    let split = with_accounts(&keys_under(&b, 23, 200, 2), 100);
    let base = testkit::mainnet(CHAIN, S, hash(), &split, &[], &[]);
    assert_eq!(base.splits, 1);
    let mut reads: Vec<_> = split
        .iter()
        .step_by(40)
        .map(|(k, a)| (*k, Some(a.clone())))
        .collect();
    reads.push((neighbour(&split[0].0), None));
    out.push(Case {
        name: "mainnet-split",
        cut: Cut::Mainnet,
        about: "a bucket of 200 accounts: split, its two depth-6 nodes in the bucket record",
        refused: vec![(split[0].0, Tamper::Node)],
        reads,
        base,
    });

    let c = keccak256(b"ground prefix");
    let ground = with_accounts(&keys_under(&c, 48, 150, 3), 1000);
    let base = testkit::mainnet(CHAIN, S, hash(), &ground, &[], &[]);
    assert_eq!(base.splits, 1);
    assert!(
        matches!(top_node(&base, &c), TrieNode::Extension { .. }),
        "the top node on the ground keys' half is an extension"
    );
    let mut reads = vec![
        (ground[0].0, Some(ground[0].1.clone())),
        (ground[149].0, Some(ground[149].1.clone())),
    ];
    // Keys that leave the extension at its first, a middle and its last nibble (6, 9, 11).
    let mut offs = Vec::new();
    for (byte, mask) in [(3, 0x10), (4, 0x01), (5, 0x01)] {
        let mut off = c;
        off.0[byte] ^= mask;
        assert_eq!(bucket_of(&off), bucket_of(&c));
        reads.push((off, None));
        offs.push(off);
    }
    // Bit 23: the bucket's other depth-6 node, which is empty.
    let mut other = c;
    other.0[2] ^= 0x01;
    assert_eq!(bucket_of(&other), bucket_of(&c));
    assert!(top_node_rlp(&base, &other).is_empty());
    reads.push((other, None));
    out.push(Case {
        name: "mainnet-extension",
        cut: Cut::Mainnet,
        about: "150 keys sharing 48 bits: a split whose top node is an extension to depth 12, the other top node empty",
        reads,
        refused: vec![(offs[1], Tamper::Path), (offs[2], Tamper::Crown)],
        base,
    });

    let d = keccak256(b"below an extension");
    let mut e = d;
    e.0[2] ^= 0x01; // bit 23: the other depth-6 node of the same bucket
    let mut accounts = with_accounts(&keys_under(&d, 24, 150, 7), 0);
    let mut keys = keys_under(&e, 40, 3, 8);
    for (i, k) in keys.iter_mut().enumerate() {
        k.0[5] = (k.0[5] & 0x0f) | ((i as u8) << 4); // nibble 10 differs: a branch at depth 10
    }
    let few = with_accounts(&keys, 500);
    accounts.extend(few.clone());
    let base = testkit::mainnet(CHAIN, S, hash(), &accounts, &[], &[]);
    assert_eq!(base.splits, 1);
    assert!(matches!(top_node(&base, &e), TrieNode::Extension { .. }));
    let below = id::node(CHAIN, S, &nibbles(&e)[..10]).unwrap();
    assert!(
        matches!(
            NodeRec::decode(&base.records[&below]).unwrap().body,
            Body::Leaves(_)
        ),
        "a leaf-form node record at depth 10"
    );
    let mut off = e;
    off.0[3] ^= 0x10; // leaves the extension at nibble 6, its first
    out.push(Case {
        name: "mainnet-leaf-node",
        cut: Cut::Mainnet,
        about: "a split bucket whose other half is an extension to a leaf-form node record at depth 10",
        reads: vec![
            (few[0].0, Some(few[0].1.clone())),
            (few[2].0, Some(few[2].1.clone())),
            (neighbour(&few[1].0), None),
            (off, None),
            (accounts[0].0, Some(accounts[0].1.clone())),
        ],
        refused: vec![(few[0].0, Tamper::Node)],
        base,
    });

    // 150 keys sharing 25 bits: nibble 6 takes 8 values only, so the depth-6 branch on
    // their half has 8 empty slots; one key on the other half, whose top node is a leaf.
    let f = keccak256(b"sparse branch");
    let mut accounts = with_accounts(&keys_under(&f, 25, 150, 9), 2000);
    let mut alone = f;
    alone.0[2] ^= 0x01; // bit 23
    let alone = (alone, account(2500));
    accounts.push(alone.clone());
    let base = testkit::mainnet(CHAIN, S, hash(), &accounts, &[], &[]);
    assert_eq!(base.splits, 1);
    assert!(matches!(top_node(&base, &alone.0), TrieNode::Leaf { .. }));
    let TrieNode::Branch { children } = top_node(&base, &f) else {
        panic!("the depth-6 node on the 150 keys' half is not a branch")
    };
    let mut gap = f;
    gap.0[3] ^= 0x80; // bit 24: nibble 6 into the other 8 values
    assert_eq!(bucket_of(&gap), bucket_of(&f));
    assert_eq!(
        children[nibbles(&gap)[6] as usize],
        ethswarm_verify::state1::trie::NodeRef::Empty,
        "the key's slot of the depth-6 branch is empty"
    );
    out.push(Case {
        name: "mainnet-sparse",
        cut: Cut::Mainnet,
        about: "a split bucket: one half a leaf node of one account, the other a branch with empty slots",
        reads: vec![
            (alone.0, Some(alone.1.clone())),
            (neighbour(&alone.0), None),
            (gap, None),
            (accounts[0].0, Some(accounts[0].1.clone())),
        ],
        refused: vec![(alone.0, Tamper::TopLeaf)],
        base,
    });
    out
}

fn render() -> String {
    let mut s = String::from(
        "# state1 reader conformance vectors (eth2swarm src/state1/vectors.rs; format: docs/state1.md).\n\
         # Regenerate: ETH2SWARM_WRITE_VECTORS=1 cargo test --locked state1::vectors\n\
         # Every case is one base of chain 1 at block 21000000, block hash 0x5a…5a. Records are SOC\n\
         # payloads (not signed here), by SOC identifier. A key is a 32-byte trie key, synthetic\n\
         # except flat-one's account key, keccak256 of 20 bytes 0x42. The mainnet-cut bases are\n\
         # synthetic: references off the tested paths are fillers, so the state root is no real\n\
         # chain's. Every read below was run by eth2swarm's step API.\n\
         #   case <name> <what it covers>\n\
         #   base <state root>\n\
         #   record <identifier> <payload>  (every record of the base)\n\
         #   account <key> <full account RLP> <identifiers asked, in order, comma-separated>\n\
         #   absent <key> <identifiers asked, in order>\n\
         #   refuse <key> <identifier> <payload>  (that record changed: the read must fail)\n",
    );
    for case in cases() {
        let recs = &case.base.records;
        let head = Head::decode(&recs[&id::head(CHAIN, &hash())]).unwrap();
        assert_eq!(
            head.cut, case.cut,
            "{}: the cut named is the base's",
            case.name
        );
        writeln!(s, "case {} {}", case.name, case.about).unwrap();
        writeln!(s, "base {:#x}", case.base.root).unwrap();
        let mut ids: Vec<_> = recs.keys().collect();
        ids.sort();
        for id in ids {
            writeln!(s, "record {id:#x} {}", hex::encode(&recs[id])).unwrap();
        }
        for (key, want) in &case.reads {
            let (got, asked) = read(recs, case.base.root, key)
                .unwrap_or_else(|e| panic!("{}: read of {key}: {e:#}", case.name));
            assert_eq!(&got, want, "{}: {key}", case.name);
            let asked = asked
                .iter()
                .map(|i| format!("{i:#x}"))
                .collect::<Vec<_>>()
                .join(",");
            match got {
                Some(a) => writeln!(s, "account {key:#x} {} {asked}", hex::encode(a.full_rlp())),
                None => writeln!(s, "absent {key:#x} {asked}"),
            }
            .unwrap();
        }
        for (key, t) in &case.refused {
            let (_, asked) = read(recs, case.base.root, key).unwrap();
            let (id, payload) = tamper(&case, key, &asked, *t);
            assert_ne!(
                payload, recs[&id],
                "{}: the tamper changes nothing",
                case.name
            );
            let mut bad = recs.clone();
            bad.insert(id, payload.clone());
            let err = read(&bad, case.base.root, key)
                .err()
                .unwrap_or_else(|| panic!("{}: a changed record was accepted", case.name));
            // The check that refuses it is the one the change is for: the root check, or a
            // format check with the root never rebuilt. A node record is refused by the
            // hash its parent holds.
            // The step API keeps an ended read's error as text, so `RootMismatch` is matched
            // by its words.
            // The root check refuses with a rebuilt root that differs, or with no trie rebuilt
            // (an all-zero group changed into a branch of one child); a format check never
            // with a differing root.
            let msg = format!("{err:#}");
            let differs = msg.contains("the records rebuild root");
            let rebuild = differs || msg.contains("the records rebuild no trie");
            match t {
                Tamper::Bucket | Tamper::TopLeaf | Tamper::Path | Tamper::Crown => {
                    assert!(rebuild, "{}: {t:?} refused by {err:#}", case.name)
                }
                Tamper::HeadBlock
                | Tamper::CrownPart
                | Tamper::PathPrefix
                | Tamper::BucketPrefix
                | Tamper::Node => assert!(!differs, "{}: {t:?} refused by {err:#}", case.name),
            }
            writeln!(s, "refuse {key:#x} {id:#x} {}", hex::encode(payload)).unwrap();
        }
    }
    s
}

#[test]
fn reader_vectors_are_what_the_builder_writes() {
    let text = render();
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(PATH);
    if std::env::var("ETH2SWARM_WRITE_VECTORS").as_deref() == Ok("1") {
        std::fs::write(&path, &text).unwrap();
        return;
    }
    let stored = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("reading {}: {e}", path.display()));
    if let Some((n, (a, b))) = stored
        .lines()
        .zip(text.lines())
        .enumerate()
        .find(|(_, (a, b))| a != b)
    {
        panic!(
            "{PATH} differs from what the builder writes now at line {}: a format change? If \
             intended, regenerate it with ETH2SWARM_WRITE_VECTORS=1\n stored: {a:.200}\n now:    {b:.200}",
            n + 1
        );
    }
    assert_eq!(
        stored.lines().count(),
        text.lines().count(),
        "{PATH} has another number of lines than the builder writes now: regenerate it with \
         ETH2SWARM_WRITE_VECTORS=1 if intended"
    );
    assert!(
        stored == text,
        "{PATH} has other line endings than the builder writes (\\n, and one at the end)"
    );
}
