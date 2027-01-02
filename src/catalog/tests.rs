use std::path::Path;
use std::time::Duration;

use alloy::primitives::B256;
use alloy::signers::local::PrivateKeySigner;
use ethswarm_verify::addr::layout::{BucketBody, HeadRecord};
use ethswarm_verify::addr::tip;
use ethswarm_verify::blocks1::layout as blocks1;
use ethswarm_verify::chain::ChainSpec;
use ethswarm_verify::lc1::record::{Kind, Record, identifier};
use ethswarm_verify::lc1::verify::optimistic_block;
use ethswarm_verify::{feed, tx1};
use serde_json::{Value, json};

use super::publish::{Outcome, Publisher, State};
use super::*;
use crate::wasp::store::tests::tempdir;
use crate::wasp::tests::start_default;

const NOW: u64 = 1_798_000_000;

/// A list of blocks1 (live, from 100) and tx1 (ended at 191) of `owner`.
fn list_json(owner: Address, batch: &B256) -> Value {
    let batch = alloy::hex::encode(batch);
    json!({"movedTo": null, "datasets": [
        {"dataset": "blocks1", "chain": 1, "owner": owner, "status": "live",
         "first": 100, "last": null, "kinds": [11, 12, 13], "batches": [batch]},
        {"dataset": "tx1", "chain": 1, "owner": owner, "status": "ended",
         "first": 64, "last": 191, "kinds": [6, 9, 10], "batches": [batch]},
    ]})
}

fn list(v: &Value) -> Result<List> {
    List::parse(&serde_json::to_vec(v).unwrap())
}

async fn put(bee: &Bee, batch: &B256, key: &PrivateKeySigner, id: B256, payload: Vec<u8>) {
    let s = crate::swarm::soc::sign(key, id, payload).unwrap();
    bee.upload_soc(batch, &key.address(), &s).await.unwrap();
}

/// The records `list_json` claims.
async fn datasets(bee: &Bee, batch: &B256, key: &PrivateKeySigner) {
    let origin = blocks1::OriginRecord {
        first_block: 100,
        first_block_hash: B256::repeat_byte(1),
    };
    put(
        bee,
        batch,
        key,
        blocks1::origin_id(1),
        origin.encode().unwrap(),
    )
    .await;
    let head = |units| HeadRecord {
        first_unit: 1,
        units,
        last_block_hash: B256::repeat_byte(2),
        last_block_timestamp: 5,
        pending: vec![],
    };
    put(bee, batch, key, tx1::layout::origin_id(1), head(2).encode()).await;
    put(
        bee,
        batch,
        key,
        tx1::layout::head_id(1, 1),
        head(3).encode(),
    )
    .await;
}

fn publisher(bee: &Bee, batch: B256) -> Publisher {
    Publisher {
        bee: bee.clone(),
        check_bee: None,
        batch,
        confirm: Duration::from_millis(50),
    }
}

fn error<T>(r: Result<T>) -> String {
    match r {
        Ok(_) => panic!("it was taken"),
        Err(e) => format!("{e:#}"),
    }
}

#[test]
fn a_list_is_read_strictly() {
    let owner = Address::repeat_byte(7);
    let good = list_json(owner, &B256::repeat_byte(9));
    assert_eq!(list(&good).unwrap().entries.len(), 2);
    let cases = [
        (
            "/datasets/0/paidUntil",
            json!("2027-01-01"),
            "unknown field",
        ),
        ("/datasets/0/base", json!(1), "unknown field"),
        ("/schema", json!(1), "unknown field"),
        ("/datasets/0/last", json!(200), "live, but"),
        ("/datasets/1/last", json!(null), "without a last"),
        ("/datasets/0/kinds", json!([12, 11]), "not ascending"),
        ("/datasets/0/batches", json!([]), "no batches"),
        ("/datasets/0/rolling", json!(true), "none is listed"),
        ("/datasets/0/dataset", json!("blocks9"), "unknown"),
        ("/datasets/0/status", json!("paused"), "unknown"),
        ("/datasets/1/dataset", json!("blocks1"), "listed twice"),
        ("/datasets", json!([]), "no datasets"),
        (
            "/movedTo",
            json!({"owner": owner, "topic": "t", "x": 1}),
            "movedTo",
        ),
    ];
    for (at, value, why) in cases {
        let mut v = good.clone();
        let (parent, field) = at.rsplit_once('/').unwrap();
        v.pointer_mut(parent).unwrap()[field] = value;
        let e = error(list(&v));
        assert!(e.contains(why), "{at}: {e}");
    }
}

#[test]
fn renders_the_documents_example() {
    let doc = include_str!("../../docs/catalog-feed.md");
    let from = doc.find("```json\n").unwrap() + 8;
    let text = &doc[from..from + doc[from..].find("```").unwrap()];
    let c = format::parse(text.as_bytes()).unwrap();
    let ours = render(c.updated, None, &c.entries).unwrap();
    // The same fields in the same order (the document breaks its lines by hand).
    let flat = |s: &str| s.split_whitespace().collect::<String>();
    assert_eq!(flat(&ours), flat(text));
}

#[tokio::test]
async fn a_dataset_is_read_before_it_is_listed() {
    let dir = tempdir();
    let bee = start_default(dir.to_path_buf()).await;
    let batch = bee.default_batch("t").await.unwrap();
    let key = PrivateKeySigner::random();
    datasets(&bee, &batch, &key).await;
    let good = list_json(key.address(), &batch);
    let now = NOW;
    let run = async |v: &Value| check::entries(&bee, &bee, &list(v).unwrap().entries, now).await;
    let checked = run(&good).await.unwrap();
    let days = checked[0].paid_until.unwrap() - now / 86_400;
    assert!(days <= 1, "a batch of a day: {days}");
    let cases = [
        ("/datasets/0/first", json!(101), "starts at block 100"),
        ("/datasets/0/kinds", json!([11, 13]), "kind 12"),
        ("/datasets/0/owner", json!(Address::ZERO), "is not there"),
        (
            "/datasets/1/last",
            json!(190),
            "not the end of one of its units",
        ),
        ("/datasets/1/last", json!(255), "is not there"),
        ("/datasets/1/first", json!(0), "starts at block 64"),
        (
            "/datasets/0/batches",
            json!([alloy::hex::encode(B256::repeat_byte(3))]),
            "knows no batch",
        ),
    ];
    for (at, value, why) in cases {
        let mut v = good.clone();
        *v.pointer_mut(at).unwrap() = value;
        let e = error(run(&v).await);
        assert!(e.contains(why), "{at}: {e}");
    }
}

#[tokio::test]
async fn publishes_one_version_of_each_update() {
    let dir = tempdir();
    let bee = start_default(dir.join("wasp")).await;
    let state = dir.join("state");
    let batch = bee.default_batch("t").await.unwrap();
    let key = PrivateKeySigner::random();
    datasets(&bee, &batch, &key).await;
    let feed_key = PrivateKeySigner::random();
    let feed = feed_of(feed_key.address());
    let p = publisher(&bee, batch);
    let mut v = list_json(key.address(), &batch);
    let one = list(&v).unwrap();
    let run = async |l: &List, first, now| p.publish(&state, &feed_key, l, first, now).await;

    assert!(error(run(&one, false, NOW).await).contains("--first"));
    let written = |r: Result<Outcome>| match r.unwrap() {
        Outcome::Written { index, .. } => index,
        o => panic!("{o:?}"),
    };
    assert_eq!(written(run(&one, true, NOW).await), 0);
    assert!(error(run(&one, true, NOW + 9).await).contains("holds updates"));
    // Nothing new, then a week's age, then another list.
    let same = run(&one, false, NOW + 60).await.unwrap();
    assert_eq!(same, Outcome::Current { index: 0 });
    assert_eq!(written(run(&one, false, NOW + 8 * 86_400).await), 1);
    v["datasets"].as_array_mut().unwrap().pop();
    let two = list(&v).unwrap();
    assert_eq!(written(run(&two, false, NOW + 8 * 86_400 + 60).await), 2);
    let back = error(run(&one, false, NOW + 8 * 86_400).await);
    assert!(back.contains("the clock says"), "{back}");

    let (index, file) = publish::newest(&bee, &feed).await.unwrap();
    let c = format::parse(&file).unwrap();
    assert_eq!((index, c.entries.len()), (2, 1));
    assert_eq!(c.updated, NOW + 8 * 86_400 + 60);
    // The feed manifest leads to the file, as `/bzz` reads it.
    let (manifest, _) = crate::site_publish::feed_manifest(&feed).unwrap();
    let url = bee
        .base_url()
        .join(&format!("bzz/{}/", alloy::hex::encode(manifest)));
    let got = reqwest::get(url.unwrap()).await.unwrap();
    assert_eq!(got.headers()["content-type"], "application/json");
    assert_eq!(got.bytes().await.unwrap(), file);

    // Another key does not go on with it, nor does an old copy of the directory.
    let other = p
        .publish(&state, &PrivateKeySigner::random(), &two, false, NOW * 2)
        .await;
    assert!(error(other).contains("holds the feed of"));
    std::fs::remove_file(state.join("update-000002.json")).unwrap();
    let old = error(run(&two, false, NOW * 2).await);
    assert!(old.contains("not the feed's newest state"), "{old}");
}

#[tokio::test]
async fn an_unfinished_update_is_put_again_as_it_was() {
    let dir = tempdir();
    let bee = start_default(dir.join("wasp")).await;
    // A node without the chunks: updates do not read back through it.
    let empty = start_default(dir.join("empty")).await;
    let state = dir.join("state");
    let batch = bee.default_batch("t").await.unwrap();
    let key = PrivateKeySigner::random();
    datasets(&bee, &batch, &key).await;
    datasets(&empty, &empty.default_batch("t").await.unwrap(), &key).await;
    let l = list(&list_json(key.address(), &batch)).unwrap();
    let mut p = publisher(&bee, batch);
    p.check_bee = Some(empty);
    let e = error(p.publish(&state, &key, &l, true, NOW).await);
    assert!(e.contains("does not read back"), "{e}");
    let saved = |dir: &Path| {
        let s = State::open(dir).unwrap();
        assert_eq!(s.updates.len(), 1);
        s.updates[0].clone()
    };
    let before = saved(&state);
    assert!(!before.confirmed);
    // The feed does not name content that was not seen.
    let address = feed_of(key.address()).address(0);
    assert!(bee.get_chunk_if_any(&address).await.unwrap().is_none());

    p.check_bee = None;
    let r = p.publish(&state, &key, &l, false, NOW + 60).await.unwrap();
    assert_eq!(r, Outcome::Current { index: 0 });
    let after = saved(&state);
    assert!(after.confirmed);
    assert_eq!((&after.update, &after.file), (&before.update, &before.file));
    let wire = bee.get_chunk(&address).await.unwrap();
    assert_eq!(alloy::hex::encode(wire), before.update);

    // One run at a time, and a changed file is refused.
    let held = State::open(&state).unwrap();
    assert!(error(State::open(&state)).contains("another run"));
    drop(held);
    let path = state.join("update-000000.json");
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, text.replacen(&NOW.to_string(), "1798000001", 1)).unwrap();
    assert!(error(State::open(&state)).contains("does not hold what it names"));
}

#[tokio::test]
async fn the_feed_moves_to_another_batch() {
    let dir = tempdir();
    let bee = start_default(dir.join("wasp")).await;
    let state = dir.join("state");
    let batch = bee.default_batch("t").await.unwrap();
    let key = PrivateKeySigner::random();
    datasets(&bee, &batch, &key).await;
    let l = list(&list_json(key.address(), &batch)).unwrap();
    let p = publisher(&bee, batch);
    p.publish(&state, &key, &l, true, NOW).await.unwrap();
    p.publish(&state, &key, &l, false, NOW + 8 * 86_400)
        .await
        .unwrap();
    let next = bee.buy_batch(24_000 * 20_000, 18, "next").await.unwrap();
    assert_eq!(publisher(&bee, next).restamp(&state).await.unwrap(), 2);
    {
        let s = State::open(&state).unwrap();
        assert!(s.updates.iter().all(|u| u.batch == next && u.confirmed));
    }
    // A run stopped inside an update: its chunks are on the batch, the state says only that
    // they were begun. Every bucket it fills up counts once.
    {
        let mut s = State::open(&state).unwrap();
        let mut u = s.updates[1].clone();
        (u.batch, u.stamping) = (batch, Some(next));
        s.save(u).unwrap();
        let p = publisher(&bee, next);
        let all: Vec<_> = s.updates.iter().collect();
        assert_eq!(p.missing(&[all[1]], &all).unwrap().len(), 0);
    }
    // No next update while an earlier one is not wholly on the batch, whichever is named.
    let later = NOW + 16 * 86_400;
    for b in [batch, next] {
        let r = publisher(&bee, b)
            .publish(&state, &key, &l, false, later)
            .await;
        assert!(error(r).contains("catalog restamp"));
    }
    assert_eq!(publisher(&bee, next).restamp(&state).await.unwrap(), 2);
    // Both updates' chunks, those they share once.
    let used: u32 = bee.buckets(&next).await.unwrap().counts.iter().sum();
    assert!((8..=14).contains(&used), "{used} chunks");
}

#[test]
fn an_update_names_its_file() {
    let r = B256::repeat_byte(4);
    let f = feed_of(Address::repeat_byte(1));
    assert_eq!(f.identifier(3), feed::identifier(&f.topic, 3));
    assert_eq!(
        feed::decode_update(&feed::encode_update(9, &r)).unwrap(),
        (9, r)
    );
}

/// addr1's tip index is listed once its publisher writes anchors: one of a block that its
/// own optimistic records name.
#[tokio::test]
async fn a_tip_index_is_read_before_it_is_listed() {
    let dir = tempdir();
    let bee = start_default(dir.to_path_buf()).await;
    let batch = bee.default_batch("t").await.unwrap();
    let key = PrivateKeySigner::random();
    let spec = ChainSpec::known(1).unwrap();
    // Mainnet's update signed at this slot (testdata/lc1).
    let slot = 15_805_532;
    let now = spec.genesis_time + (slot + 3) * spec.seconds_per_slot;
    let entry = json!({"movedTo": null, "datasets": [
        {"dataset": "addr1-tip", "chain": 1, "owner": key.address(), "status": "live",
         "kinds": [7, 8], "rolling": true},
        {"dataset": "head", "chain": 1, "owner": key.address(), "status": "live",
         "kinds": [18, 27], "rolling": true}]});
    // Its own entry only: the head's is checked by its records.
    let run =
        async |v: &Value| check::entries(&bee, &bee, &list(v).unwrap().entries[..1], now).await;
    for (at, value) in [
        ("/datasets/0/status", json!("retiring")),
        ("/datasets/0/owner", json!(Address::ZERO)),
        ("/datasets/1/status", json!("retiring")),
        ("/datasets/1/chain", json!(100)),
    ] {
        let mut v = entry.clone();
        *v.pointer_mut(at).unwrap() = value;
        assert!(error(list(&v)).contains("beside the live head"), "{at}");
    }
    let none = "no anchor of a block of the last 64 slots";
    assert!(error(run(&entry).await).contains(none));

    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/testdata/lc1/optimistic-mainnet-15805532.ssz"
    );
    let ssz = std::fs::read(path).unwrap();
    let record = Record::build(
        Kind::Optimistic,
        slot,
        [6, 0, 0, 0],
        &ssz,
        &mut |_, _, _| Ok(()),
    );
    let id = identifier(1, Kind::Optimistic, slot);
    put(&bee, &batch, &key, id, record.unwrap().encode().unwrap()).await;
    // The head without its index.
    assert!(error(run(&entry).await).contains(none));

    let (n, hash) = optimistic_block(&spec, &ssz).unwrap();
    let block = n.unwrap();
    // The hashes of the other pieces do not matter here.
    let named = |hash| tip::Named { hash, buckets: 1 };
    let (groups, blocks) = tip::shape(block);
    let mut anchor = tip::Anchor {
        roles: tip::TIP_ROLES,
        block,
        below: B256::repeat_byte(1),
        groups: (0..groups).map(|_| named(B256::repeat_byte(2))).collect(),
        blocks: (0..blocks).map(|_| named(B256::repeat_byte(3))).collect(),
    };
    let last = anchor.blocks.last_mut().or(anchor.groups.last_mut());
    last.unwrap().hash = hash;
    let id = tip::anchor_id(1, tip::TIP_ROLES, &hash);
    put(&bee, &batch, &key, id, anchor.encode().unwrap()).await;
    // An anchor whose piece has no bucket.
    assert!(error(run(&entry).await).contains("bucket 0 of the tip index's block"));

    let piece = anchor.pieces()[0];
    let bucket = tip::Bucket {
        roles: tip::TIP_ROLES,
        level: piece.level,
        last: piece.last,
        bucket: 0,
        body: BucketBody::Inline(vec![]),
    };
    let id = tip::bucket_id(1, tip::TIP_ROLES, piece.level, &hash, 0);
    put(&bee, &batch, &key, id, bucket.encode().unwrap()).await;
    run(&entry).await.unwrap();
    for (kinds, why) in [(json!([8]), "kind 7"), (json!([7]), "kind 8")] {
        let mut v = entry.clone();
        v["datasets"][0]["kinds"] = kinds;
        assert!(error(run(&v).await).contains(why), "{why}");
    }
}
