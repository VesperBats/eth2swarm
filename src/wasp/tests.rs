//! Wasp against eth2swarm's own Bee client.

use super::*;
use crate::swarm::bee::{BEE_FACTORY_CHAIN, Bee};
use crate::swarm::file::{chunk_wire, file_reference};
use crate::swarm::soc;
use alloy::signers::local::PrivateKeySigner;
pub(crate) use store::tests::tempdir;

fn options(data: PathBuf) -> Options {
    Options {
        listen: "127.0.0.1:0".parse().unwrap(),
        tailscale: false,
        read_listen: None,
        write_token: None,
        min_free_percent: 0.0,
        data,
        chain_id: BEE_FACTORY_CHAIN,
        webapp_feed: vec![B256::ZERO],
        sync: false,
        delay_ms: (0, 0),
        error_rate: 0.0,
        seed: Some(1),
        block_secs: 1,
        price: 24_000,
        minimum_validity_blocks: 17_280,
        usable_after_secs: 0,
        initial_batch_depth: 20,
        initial_batch_days: 1,
        no_initial_batch: false,
        max_body_bytes: 64 << 20,
    }
}

/// Wasp on a free port with the tests' options (an initial batch of depth 20), its data in
/// `data`: for other modules' tests.
pub(crate) async fn start_default(data: PathBuf) -> Bee {
    // The server's router holds the app.
    start(options(data)).await.0
}

/// Wasp on a free port, as `run` builds it but without the signal handling.
async fn start(opts: Options) -> (Bee, Shared) {
    let store = Arc::new(Store::open(&opts.data, opts.sync).unwrap());
    let chain = Chain {
        block_secs: opts.block_secs,
        price: opts.price,
        minimum_validity_blocks: opts.minimum_validity_blocks,
        usable_after_secs: opts.usable_after_secs,
    };
    let initial =
        (!opts.no_initial_batch).then_some((opts.initial_batch_depth, opts.initial_batch_days));
    let batches = Batches::open(&opts.data, chain, &store, initial).unwrap();
    let app = Arc::new(App {
        store,
        batches,
        chaos: Chaos {
            state: AtomicU64::new(opts.seed.unwrap()),
            delay_ms: opts.delay_ms,
            error_rate: opts.error_rate,
        },
        chain_id: opts.chain_id,
        webapp_feeds: opts.webapp_feed.clone(),
        max_body: opts.max_body_bytes,
        writes: Arc::default(),
        stopping: Default::default(),
        write_token: opts.write_token.clone(),
        disk: Disk::new(opts.data.clone(), opts.min_free_percent),
    });
    let bee = serve(&app, false).await;
    (bee, app)
}

/// A client of `app` on a new listener, read-only or not.
async fn serve(app: &Shared, read_only: bool) -> Bee {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = router(app.clone(), read_only);
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    Bee::new(format!("http://{addr}/").parse().unwrap())
        .unwrap()
        .with_retries(1)
}

#[tokio::test]
async fn the_client_uploads_and_reads_back_through_wasp() {
    let dir = tempdir();
    let (bee, _app) = start(options(dir.to_path_buf())).await;
    assert_eq!(bee.wallet_chain().await.unwrap(), BEE_FACTORY_CHAIN);
    let batch = bee.default_batch("test").await.unwrap();
    let info = bee.immutable_batch(&batch, "batch").await.unwrap();
    assert_eq!((info.depth, info.bucket_depth, info.usable), (20, 16, true));
    assert!(info.ttl > 80_000, "{}", info.ttl);

    // A content-addressed chunk.
    let wire = chunk_wire(5, b"hello");
    let address = bee.upload_chunk(&batch, wire.clone()).await.unwrap();
    assert_eq!(address, cac_address(5, b"hello"));
    assert_eq!(bee.get_chunk(&address).await.unwrap(), wire);

    // A SOC, read back in wire form and verified as the client does.
    let signer = PrivateKeySigner::random();
    let id = B256::repeat_byte(9);
    let signed = soc::sign(&signer, id, b"soc payload".to_vec()).unwrap();
    let soc_addr = bee
        .upload_soc(&batch, &signer.address(), &signed)
        .await
        .unwrap();
    assert_eq!(soc_addr, soc_address(&id, &signer.address()));
    let raw = bee.get_chunk(&soc_addr).await.unwrap();
    assert_eq!(raw, signed.wire());
    assert_eq!(
        soc::verify(&raw, &soc_addr, &signer.address()).unwrap(),
        b"soc payload"
    );

    // Files: the reference is the one the client computes, of any size.
    for len in [0, 1, 4096, 4097, 128 * 4096 + 1, 300_000] {
        let data: Vec<u8> = (0..len).map(|i| (i * 7 + len) as u8).collect();
        let r = bee.upload_file(&batch, data.clone()).await.unwrap();
        assert_eq!(r, file_reference(&data), "len {len}");
        assert_eq!(bee.get_bytes(&r, 1 << 20).await.unwrap(), data, "len {len}");
        assert_eq!(bee.upload_bytes(&batch, data.clone()).await.unwrap(), r);
    }

    // Stamps are counted per bucket, once per chunk.
    let buckets = bee.buckets(&batch).await.unwrap();
    assert_eq!(buckets.upper_bound, 16);
    assert_eq!(buckets.counts[bucket(&address)], 1);
    bee.upload_chunk(&batch, wire).await.unwrap();
    assert_eq!(
        bee.buckets(&batch).await.unwrap().counts[bucket(&address)],
        1
    );
    let state = bee.chain_state().await.unwrap();
    assert_eq!(state.current_price, 24_000);
    assert_eq!(state.minimum_validity_blocks, Some(17_280));
}

async fn raw(
    app: &Bee,
    method: reqwest::Method,
    path: &str,
    headers: &[(&str, &str)],
    body: Vec<u8>,
) -> (u16, Value) {
    let mut req = reqwest::Client::new().request(method, app.base_url().join(path).unwrap());
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let resp = req.body(body).send().await.unwrap();
    let code = resp.status().as_u16();
    let text = resp.text().await.unwrap();
    (
        code,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    )
}

#[tokio::test]
async fn errors_are_bees() {
    let dir = tempdir();
    let (bee, _app) = start(options(dir.to_path_buf())).await;
    let batch = hex::encode(bee.default_batch("t").await.unwrap());
    let unknown = hex::encode(B256::repeat_byte(1));
    use reqwest::Method as M;
    type Case<'a> = (M, String, Vec<(&'a str, &'a str)>, Vec<u8>, u16, &'a str);
    let cases: Vec<Case> = vec![
        (
            M::GET,
            format!("chunks/{unknown}"),
            vec![],
            vec![],
            404,
            "chunk not found",
        ),
        (
            M::GET,
            "chunks/xyz".into(),
            vec![],
            vec![],
            400,
            "invalid path params",
        ),
        (
            M::GET,
            format!("bytes/{unknown}"),
            vec![],
            vec![],
            404,
            "Not Found",
        ),
        (
            M::GET,
            format!("stamps/{unknown}"),
            vec![],
            vec![],
            404,
            "issuer does not exist",
        ),
        (
            M::POST,
            "chunks".into(),
            vec![],
            vec![0; 9],
            400,
            "Either 'Swarm-Postage-Stamp' or 'Swarm-Postage-Batch-Id' header must be set in the request",
        ),
        (
            M::POST,
            "chunks".into(),
            vec![("swarm-postage-batch-id", unknown.as_str())],
            vec![0; 9],
            404,
            "batch with id not found",
        ),
        (
            M::POST,
            "chunks".into(),
            vec![("swarm-postage-batch-id", "zz")],
            vec![0; 9],
            400,
            "invalid header params",
        ),
        (
            M::POST,
            "chunks".into(),
            vec![("swarm-postage-batch-id", batch.as_str())],
            vec![0; 3],
            400,
            "insufficient data length",
        ),
        (
            M::POST,
            format!(
                "soc/{}/{unknown}?sig={}",
                hex::encode([1u8; 20]),
                hex::encode([1u8; 65])
            ),
            vec![("swarm-postage-batch-id", batch.as_str())],
            vec![0; 9],
            401,
            "invalid chunk",
        ),
        (
            M::POST,
            "stamps/1000/17".into(),
            vec![],
            vec![],
            400,
            "insufficient amount for 24h minimum validity",
        ),
        (
            M::GET,
            "debugstore".into(),
            vec![],
            vec![],
            404,
            "Not Found",
        ),
    ];
    for (method, path, headers, body, code, message) in cases {
        let (got, v) = raw(&bee, method.clone(), &path, &headers, body).await;
        assert_eq!(
            (got, v["message"].as_str()),
            (code, Some(message)),
            "{method} {path}: {v}"
        );
        assert_eq!(v["code"], code, "{method} {path}");
    }
}

#[tokio::test]
async fn bought_batches_fill_up_and_survive_a_restart() {
    let dir = tempdir();
    let (bee, app) = start(Options {
        no_initial_batch: true,
        ..options(dir.clone())
    })
    .await;
    assert!(bee.stamps().await.unwrap().is_empty());
    // As the e2e script buys one.
    let (code, v) = raw(
        &bee,
        reqwest::Method::POST,
        "stamps/420000000/17?label=e2e",
        &[("immutable", "true")],
        vec![],
    )
    .await;
    assert_eq!(code, 201, "{v}");
    let id: B256 = v["batchID"].as_str().unwrap().parse().unwrap();
    let info = bee.batch(&id).await.unwrap().unwrap();
    assert!(info.usable && info.immutable == Some(true) && info.label == "e2e");
    assert!((9_984..19_968).contains(&info.ttl), "{}", info.ttl);
    // Depth 17: two chunks per bucket. Fill this chunk's bucket with two other stamps (finding
    // real chunks for one bucket takes some 65,536 hashes), then upload it.
    let wire = chunk_wire(4, b"full");
    let address = cac_address(4, b"full");
    let slot = app.batches.for_upload(&id).unwrap();
    app.batches.stamp(slot, bucket(&address)).unwrap();
    app.batches.stamp(slot, bucket(&address)).unwrap();
    let e = format!(
        "{:#}",
        bee.upload_chunk(&id, wire.clone()).await.unwrap_err()
    );
    assert!(
        e.contains("402") && e.contains("batch is overissued"),
        "{e}"
    );
    assert_eq!(bee.batch(&id).await.unwrap().unwrap().utilization, 2);
    let other = chunk_wire(4, b"other");
    bee.upload_chunk(&id, other.clone()).await.unwrap();
    // Restart on the same directory after a clean save: everything is still there.
    app.batches.save(true).unwrap();
    drop(app);
    let (bee, app) = start(Options {
        no_initial_batch: true,
        ..options(dir.to_path_buf())
    })
    .await;
    assert_eq!(bee.batch(&id).await.unwrap().unwrap().utilization, 2);
    assert_eq!(
        bee.get_chunk(&cac_address(4, b"other")).await.unwrap(),
        other
    );
    assert!(bee.get_chunk(&address).await.is_err());
    // A dilution (Bee's `PATCH /stamps/dilute`), on a batch with ten times the value: depth 18
    // holds four chunks per bucket, the counts and the amount stay, the TTL halves, and the
    // chunk an overissued bucket refused fits.
    let (code, v) = raw(
        &bee,
        reqwest::Method::POST,
        "stamps/4200000000/17",
        &[],
        vec![],
    )
    .await;
    assert_eq!(code, 201, "{v}");
    let id: B256 = v["batchID"].as_str().unwrap().parse().unwrap();
    let slot = app.batches.for_upload(&id).unwrap();
    app.batches.stamp(slot, bucket(&address)).unwrap();
    app.batches.stamp(slot, bucket(&address)).unwrap();
    assert!(bee.upload_chunk(&id, wire.clone()).await.is_err());
    let before = bee.batch(&id).await.unwrap().unwrap();
    let amount = app.batches.get(&id).unwrap()["amount"].clone();
    let saved = |dir: &std::path::Path| -> (u64, u128) {
        let state: Value =
            serde_json::from_slice(&std::fs::read(dir.join("state.json")).unwrap()).unwrap();
        let rec = state["batches"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["id"] == id.to_string())
            .unwrap()
            .clone();
        assert_eq!(rec["amount"], amount);
        (
            rec["depth"].as_u64().unwrap(),
            rec["value"].as_str().unwrap().parse().unwrap(),
        )
    };
    let old = saved(&dir);
    let (code, v) = raw(
        &bee,
        reqwest::Method::PATCH,
        &format!("stamps/dilute/{id:x}/18"),
        &[],
        vec![],
    )
    .await;
    assert_eq!(code, 202, "{v}");
    assert_eq!(
        v["batchID"].as_str().unwrap(),
        format!("{id:x}").trim_start_matches("0x")
    );
    let info = bee.batch(&id).await.unwrap().unwrap();
    assert_eq!((info.depth, info.utilization), (18, 2));
    assert_eq!(app.batches.get(&id).unwrap()["amount"], amount);
    // Written to state.json by the dilution itself, before anything else writes it: depth
    // 18, and about half the value left (the old one held 4.2e9 more than the total).
    let new = saved(&dir);
    assert_eq!((old.0, new.0), (17, 18));
    let shed = old.1 - new.1;
    assert!((2_090_000_000..=2_100_000_000).contains(&shed), "{shed}");
    assert!(
        (before.ttl / 2 - 2..=before.ttl / 2 + 1).contains(&info.ttl),
        "{} -> {}",
        before.ttl,
        info.ttl
    );
    bee.upload_chunk(&id, wire.clone()).await.unwrap();
    assert_eq!(bee.batch(&id).await.unwrap().unwrap().utilization, 3);
    // Refused: not deeper, a TTL under the minimum validity (depth 22 leaves a 32nd), an
    // unknown batch, a malformed depth. None of them changes the batch.
    for (path, want, message) in [
        (format!("stamps/dilute/{id:x}/18"), 400, "invalid depth"),
        (format!("stamps/dilute/{id:x}/17"), 400, "invalid depth"),
        (
            format!("stamps/dilute/{id:x}/22"),
            400,
            "insufficient amount for 24h minimum validity",
        ),
        (
            format!("stamps/dilute/{:x}/20", B256::repeat_byte(7)),
            404,
            "issuer does not exist",
        ),
        (
            format!("stamps/dilute/{id:x}/x"),
            400,
            "invalid path params",
        ),
    ] {
        let (code, v) = raw(&bee, reqwest::Method::PATCH, &path, &[], vec![]).await;
        assert_eq!(
            (code, v["message"].as_str()),
            (want, Some(message)),
            "{path}: {v}"
        );
    }
    assert_eq!(bee.batch(&id).await.unwrap().unwrap().depth, 18);
    // A mutable batch is not diluted.
    let (code, v) = raw(
        &bee,
        reqwest::Method::POST,
        "stamps/4200000000/17",
        &[("immutable", "false")],
        vec![],
    )
    .await;
    assert_eq!(code, 201, "{v}");
    let mutable = v["batchID"].as_str().unwrap().to_string();
    let (code, v) = raw(
        &bee,
        reqwest::Method::PATCH,
        &format!("stamps/dilute/{mutable}/18"),
        &[],
        vec![],
    )
    .await;
    assert_eq!(
        (code, v["message"].as_str()),
        (400, Some("wasp: only an immutable batch is diluted")),
        "{v}"
    );
    // The new depth survives a restart without a clean save, which counts the stamps again
    // from the store (where the two set by hand are not).
    drop(app);
    let (bee, _app) = start(Options {
        no_initial_batch: true,
        ..options(dir.to_path_buf())
    })
    .await;
    let info = bee.batch(&id).await.unwrap().unwrap();
    assert_eq!((info.depth, info.utilization), (18, 1));
}

#[tokio::test]
async fn injected_failures_and_delays() {
    let (dir, dir2) = (tempdir(), tempdir());
    let (bee, app) = start(Options {
        error_rate: 1.0,
        ..options(dir.to_path_buf())
    })
    .await;
    let e = format!("{:#}", bee.wallet_chain().await.unwrap_err());
    assert!(
        e.contains("500") && e.contains("wasp: injected failure"),
        "{e}"
    );
    // A purchase is never failed: a 500 to one would count as maybe bought.
    let id = bee.buy_batch(420_000_000, 17, "chaos").await.unwrap();
    // A dilution may be: it changes nothing then.
    let resp = reqwest::Client::new()
        .patch(format!("{}stamps/dilute/{id:x}/18", bee.base_url()))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::INTERNAL_SERVER_ERROR);
    assert!(
        resp.text()
            .await
            .unwrap()
            .contains("wasp: injected failure")
    );
    assert_eq!(app.batches.get(&id).unwrap()["depth"], 17);
    // Every other request still fails, uploads included.
    let resp = reqwest::Client::new()
        .post(format!("{}chunks", bee.base_url()))
        .body(vec![0u8; 8])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::INTERNAL_SERVER_ERROR);
    assert!(
        resp.text()
            .await
            .unwrap()
            .contains("wasp: injected failure")
    );

    let (bee, _app) = start(Options {
        delay_ms: (150, 150),
        ..options(dir2.to_path_buf())
    })
    .await;
    let t = std::time::Instant::now();
    bee.wallet_chain().await.unwrap();
    assert!(t.elapsed() >= Duration::from_millis(150));

    let chaos = Chaos {
        state: AtomicU64::new(7),
        delay_ms: (10, 20),
        error_rate: 0.5,
    };
    let draws: Vec<_> = (0..1000).map(|_| chaos.draw()).collect();
    assert!(
        draws
            .iter()
            .all(|(d, _)| (10..=20).contains(&(d.as_millis() as u64)))
    );
    let fails = draws.iter().filter(|(_, f)| *f).count();
    assert!((400..600).contains(&fails), "{fails}");
    assert_eq!(parse_delay("5..9"), Ok((5, 9)));
    assert_eq!(parse_delay("5"), Ok((5, 5)));
    assert!(parse_delay("9..5").is_err());
    assert!(parse_delay("0..18446744073709551615").is_err());
    assert_eq!(parse_price("24000"), Ok(24_000));
    assert!(parse_price("0").is_err() && parse_price(&(1u128 << 81).to_string()).is_err());
}

#[tokio::test]
async fn reads_writes_token_and_disk_floor() {
    let dir = tempdir();
    let (open, app) = start(Options {
        write_token: Some("s3cret".into()),
        ..options(dir.to_path_buf())
    })
    .await;
    let batch = open.default_batch("t").await.unwrap();
    let wire = chunk_wire(3, b"abc");
    // No token, a wrong one: refused; the right one: stored.
    let e = format!(
        "{:#}",
        open.upload_chunk(&batch, wire.clone()).await.unwrap_err()
    );
    assert!(e.contains("401"), "{e}");
    // A blank token after a real one leaves none.
    let cleared = open
        .clone()
        .with_token(Some("s3cret"))
        .unwrap()
        .with_token(Some(" "))
        .unwrap();
    let e = format!(
        "{:#}",
        cleared
            .upload_chunk(&batch, wire.clone())
            .await
            .unwrap_err()
    );
    assert!(e.contains("401"), "{e}");
    // On the purchase's own client too.
    let e = cleared.buy_batch(420_000_000, 17, "t").await.unwrap_err();
    assert!(
        e.downcast_ref::<crate::swarm::bee::Refused>().is_some(),
        "{e:#}"
    );
    assert!(format!("{e:#}").contains("401"), "{e:#}");
    let wrong = open.clone().with_token(Some("nope")).unwrap();
    assert!(wrong.upload_chunk(&batch, wire.clone()).await.is_err());
    let writer = open.clone().with_token(Some("s3cret")).unwrap();
    let address = writer.upload_chunk(&batch, wire.clone()).await.unwrap();
    // A purchase too: it goes out on a client of its own (Bee::buy_batch_within).
    let e = open.buy_batch(420_000_000, 17, "t").await.unwrap_err();
    // A refusal: nothing spent (what the rolling batch manager relies on).
    assert!(
        e.downcast_ref::<crate::swarm::bee::Refused>().is_some(),
        "{e:#}"
    );
    assert!(format!("{e:#}").contains("401"), "{e:#}");
    writer.buy_batch(420_000_000, 17, "t").await.unwrap();
    // Reads need no token.
    assert_eq!(open.get_chunk(&address).await.unwrap(), wire);
    // The scheme is case-insensitive; a bare token or another scheme is refused.
    let id = hex::encode(batch);
    let stamp = [("swarm-postage-batch-id", id.as_str())];
    for (auth, want) in [
        ("bearer  s3cret", 201),
        ("s3cret", 401),
        ("Basic s3cret", 401),
    ] {
        let headers = [stamp[0], ("authorization", auth)];
        let (code, _) = raw(
            &open,
            reqwest::Method::POST,
            "chunks",
            &headers,
            wire.clone(),
        )
        .await;
        assert_eq!(code, want, "{auth}");
    }

    // The read-only listener reads, and refuses writes even with the token.
    let reader = serve(&app, true).await;
    assert_eq!(reader.get_chunk(&address).await.unwrap(), wire);
    assert_eq!(reader.batch(&batch).await.unwrap().unwrap().depth, 20);
    let ro = reader.clone().with_token(Some("s3cret")).unwrap();
    let e = format!(
        "{:#}",
        ro.upload_chunk(&batch, chunk_wire(1, b"x"))
            .await
            .unwrap_err()
    );
    assert!(e.contains("404"), "{e}");
    let (code, _) = raw(
        &reader,
        reqwest::Method::POST,
        &format!("chunks/{}", hex::encode(address)),
        &[],
        vec![],
    )
    .await;
    assert_eq!(code, 405);

    // A floor above the free space refuses writes with 507, reads go on.
    let dir2 = tempdir();
    let (full, _app) = start(Options {
        min_free_percent: 100.5,
        ..options(dir2.to_path_buf())
    })
    .await;
    let b = full.default_batch("t").await.unwrap();
    let e = format!(
        "{:#}",
        full.upload_chunk(&b, wire.clone()).await.unwrap_err()
    );
    assert!(
        e.contains("507") && e.contains("of the disk is free"),
        "{e}"
    );
    assert!(full.get_chunk(&address).await.is_err());
    assert!(free_percent(&dir2).unwrap() > 0.0);
}

#[tokio::test]
async fn run_refuses_an_empty_token_and_colliding_listeners() {
    let dir = tempdir();
    let e = refused(Options {
        write_token: Some("  ".into()),
        ..options(dir.to_path_buf())
    })
    .await;
    assert!(format!("{e:#}").contains("empty"), "{e:#}");
    for read in [
        "0.0.0.0:1833",
        "127.0.0.1:1833",
        "[::ffff:127.0.0.1]:1833",
        "[::ffff:0.0.0.0]:1833",
    ] {
        let e = refused(Options {
            read_listen: Some(read.parse().unwrap()),
            listen: "127.0.0.1:1833".parse().unwrap(),
            ..options(dir.to_path_buf())
        })
        .await;
        assert!(format!("{e:#}").contains("port of its own"), "{e:#}");
    }
    let e = refused(Options {
        tailscale: true,
        listen: "0.0.0.0:1833".parse().unwrap(),
        ..options(dir.to_path_buf())
    })
    .await;
    assert!(format!("{e:#}").contains("--tailscale"), "{e:#}");
}

/// `run`'s error; a start that is not refused fails the test instead of serving on.
async fn refused(opts: Options) -> anyhow::Error {
    tokio::time::timeout(Duration::from_secs(30), run(opts))
        .await
        .expect("run was not refused")
        .unwrap_err()
}

#[test]
fn disk_space_unknown_when_unreadable() {
    let dir = tempdir();
    let disk = Disk::new(dir.join("missing"), 10.0);
    assert_eq!(disk.space(), Space::Unknown);
    assert_eq!(Disk::new(dir.to_path_buf(), 0.0).space(), Space::Enough);
}

/// A free port on 127.0.0.1.
fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

#[tokio::test]
async fn stop_saves_counts_without_waiting_for_reads() {
    let dir = tempdir();
    let (write_port, read_port) = (free_port(), free_port());
    let opts = Options {
        listen: format!("127.0.0.1:{write_port}").parse().unwrap(),
        read_listen: Some(format!("127.0.0.1:{read_port}").parse().unwrap()),
        ..options(dir.to_path_buf())
    };
    let (tx, rx) = tokio::sync::watch::channel(0u32);
    let signal = move || {
        let mut rx = rx.clone();
        let seen = *rx.borrow();
        async move {
            let _ = rx.wait_for(|n| *n > seen).await;
        }
    };
    let server = tokio::spawn(run_until(opts.clone(), signal));
    let bee = Bee::new(format!("http://127.0.0.1:{write_port}/").parse().unwrap())
        .unwrap()
        .with_retries(1);
    let started = std::time::Instant::now();
    let batch = loop {
        match bee.default_batch("t").await {
            Ok(b) => break b,
            Err(e) => {
                if server.is_finished() {
                    panic!("wasp did not start: {:?}", server.await);
                }
                assert!(started.elapsed() < Duration::from_secs(30), "{e:#}");
                tokio::time::sleep(Duration::from_millis(50)).await
            }
        }
    };
    bee.upload_chunk(&batch, chunk_wire(3, b"abc"))
        .await
        .unwrap();
    // A reader that sends half a request and waits: it must not hold the stop.
    use tokio::io::AsyncWriteExt;
    let mut held = tokio::net::TcpStream::connect(("127.0.0.1", read_port))
        .await
        .unwrap();
    held.write_all(b"GET /chunks/").await.unwrap();
    tx.send(1).unwrap();
    tokio::time::timeout(Duration::from_secs(10), server)
        .await
        .expect("the stop waited for a read")
        .unwrap()
        .unwrap();
    drop(held);
    // Saved clean: the next start takes the counts as they are.
    let state: Value =
        serde_json::from_slice(&std::fs::read(dir.join("state.json")).unwrap()).unwrap();
    assert_eq!(state["clean"], Value::Bool(true), "{state}");
}

#[tokio::test]
async fn stopping_refuses_writes_and_readiness() {
    let dir = tempdir();
    let (bee, app) = start(options(dir.to_path_buf())).await;
    let batch = bee.default_batch("t").await.unwrap();
    let id = hex::encode(batch);
    // A write that starts counting before the stop is waited for.
    let early = Writing::start(&app).unwrap();
    app.stopping.store(true, Ordering::SeqCst);
    assert_eq!(app.writes.load(Ordering::SeqCst), 1);
    // One that comes after it is refused, and leaves no count behind.
    assert!(Writing::start(&app).is_err());
    assert_eq!(app.writes.load(Ordering::SeqCst), 1);
    drop(early);
    assert_eq!(app.writes.load(Ordering::SeqCst), 0);
    let stamp = [("swarm-postage-batch-id", id.as_str())];
    let (code, _) = raw(
        &bee,
        reqwest::Method::POST,
        "chunks",
        &stamp,
        chunk_wire(1, b"x"),
    )
    .await;
    assert_eq!(code, 503);
    let (code, _) = raw(&bee, reqwest::Method::GET, "readiness", &[], vec![]).await;
    assert_eq!(code, 503);
}

#[test]
fn content_chunks_replace_damaged_or_malformed_ones() {
    let address_of =
        |w: &[u8]| cac_address(u64::from_le_bytes(w[..8].try_into().unwrap()), &w[8..]);
    let r = |stored: &[u8], new: &[u8]| replaces(&address_of(new))(stored, new);
    let good = chunk_wire(4, b"leaf");
    let padded = chunk_wire(4, b"leaf\0");
    assert!(!r(&good, &padded));
    assert!(r(&padded, &good));
    assert!(!r(&padded, &chunk_wire(4, b"leaf\0\0")));
    // An intermediate chunk of two leaves holds two references.
    let (three, two) = (chunk_wire(5000, &[0; 96]), chunk_wire(5000, &[0; 64]));
    assert!(r(&three, &two) && !r(&two, &three));
    // A span with its top byte set: not by the length rule.
    let (odd, odd_padded) = (chunk_wire(1 << 60, b"x"), chunk_wire(1 << 60, b"x\0"));
    assert!(!r(&odd, &odd_padded));
    // Stored bytes damaged on disk: any good copy replaces them.
    let mut damaged = good.clone();
    damaged[9] ^= 1;
    assert!(r(&damaged, &good));
    // Also by a padded copy, and when the damage made the record too long to hash.
    let mut damaged_padded = padded.clone();
    damaged_padded[9] ^= 1;
    assert!(r(&damaged_padded, &good));
    let mut oversized = good.clone();
    oversized.resize(8 + 4096 + 50, 0);
    assert!(r(&oversized, &good));
}

/// A GET without redirects: status, headers and body.
async fn bzz_get(bee: &Bee, path: &str) -> (u16, HeaderMap, Vec<u8>) {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let resp = client
        .get(bee.base_url().join(path).unwrap())
        .send()
        .await
        .unwrap();
    let (code, headers) = (resp.status().as_u16(), resp.headers().clone());
    (code, headers, resp.bytes().await.unwrap().to_vec())
}

/// Every chunk of `mem` uploaded to `bee` (SOCs through `/soc`).
async fn upload_all(bee: &Bee, mem: &crate::swarm::bzz::tests::Mem, owner: Address) {
    let batch = bee.usable_batch().await.unwrap();
    let chunks: Vec<_> = mem.0.lock().unwrap().clone().into_iter().collect();
    for (address, wire) in chunks {
        if wire.len() > 8 + CHUNK_SIZE
            || cac_address(
                u64::from_le_bytes(wire[..8].try_into().unwrap()),
                &wire[8..],
            ) != address
        {
            assert_eq!(
                bee.upload_soc_wire(&batch, &owner, &wire).await.unwrap(),
                address
            );
        } else {
            assert_eq!(bee.upload_chunk(&batch, wire).await.unwrap(), address);
        }
    }
}

#[tokio::test]
async fn bzz_serves_a_site_and_its_feed_as_bee_does() {
    use crate::swarm::bzz::{Feed, tests as t};
    let dir = tempdir();
    let (bee, app) = start(options(dir.to_path_buf())).await;
    let mem = t::Mem::default();
    let signer = PrivateKeySigner::random();
    let feed = Feed {
        owner: signer.address(),
        topic: alloy::primitives::keccak256("site"),
    };
    let old = t::site(&mem, [0; 32], b"old");
    let new = t::site(&mem, [9; 32], b"new");
    let manifest = t::feed_manifest(&mem, &feed);
    for (i, target) in [old, new].into_iter().enumerate() {
        let (a, w) = t::update(&signer, &feed, i as u64, target);
        mem.soc(a, w);
    }
    upload_all(&bee, &mem, signer.address()).await;
    let site = hex::encode(new);

    let (code, h, body) = bzz_get(&bee, &format!("bzz/{site}/")).await;
    assert_eq!((code, body.as_slice()), (200, &b"new"[..]));
    assert_eq!(h["content-type"], "text/html; charset=utf-8");
    assert_eq!(h["content-disposition"], "inline; filename=\"index.html\"");
    assert!(!h.contains_key("swarm-feed-index"));
    let (code, h, body) = bzz_get(&bee, &format!("bzz/{site}/a/b.css")).await;
    assert_eq!((code, body.as_slice()), (200, &b"body{}"[..]));
    assert_eq!(h["content-type"], "text/css");
    // No Content-Type in the manifest: guessed from the name.
    let (code, h, body) = bzz_get(&bee, &format!("bzz/{site}/a/c.js")).await;
    assert_eq!((code, body.len()), (200, 9000));
    assert_eq!(h["content-type"], "text/javascript; charset=utf-8");
    let (code, h, _) = bzz_get(&bee, &format!("bzz/{site}")).await;
    assert_eq!(
        (code, h["location"].to_str().unwrap()),
        (308, format!("{site}/").as_str())
    );
    for missing in ["a/", "a/x", "index.htm"] {
        assert_eq!(
            bzz_get(&bee, &format!("bzz/{site}/{missing}")).await.0,
            404,
            "{missing}"
        );
    }
    assert_eq!(
        bzz_get(&bee, &format!("bzz/{}/", hex::encode([3u8; 32])))
            .await
            .0,
        404
    );
    assert_eq!(bzz_get(&bee, "bzz/nothex/").await.0, 400);

    // The feed manifest serves the newest update's site, on the read listener too.
    let reader = serve(&app, true).await;
    for node in [&bee, &reader] {
        let (code, h, body) = bzz_get(node, &format!("bzz/{}/", hex::encode(manifest))).await;
        assert_eq!((code, body.as_slice()), (200, &b"new"[..]));
        assert_eq!(h["swarm-feed-index"], "0000000000000001");
        assert_eq!(h["swarm-feed-resolved-version"], "v1");
        assert_eq!(
            h["access-control-expose-headers"],
            "Swarm-Feed-Index, Swarm-Feed-Resolved-Version"
        );
        let (code, _, body) =
            bzz_get(node, &format!("bzz/{}/a/b.css", hex::encode(manifest))).await;
        assert_eq!((code, body.as_slice()), (200, &b"body{}"[..]));
    }
}

#[tokio::test]
async fn bzz_copy_copies_a_feed_site_and_then_only_what_is_new() {
    use crate::swarm::bzz::{Feed, tests as t};
    let (d1, d2) = (tempdir(), tempdir());
    let (from, _) = start(options(d1.to_path_buf())).await;
    let (to, _) = start(options(d2.to_path_buf())).await;
    let batch = to.usable_batch().await.unwrap();
    let signer = PrivateKeySigner::random();
    let feed = Feed {
        owner: signer.address(),
        topic: alloy::primitives::keccak256("site"),
    };
    let mem = t::Mem::default();
    let manifest = t::feed_manifest(&mem, &feed);
    let first = t::site(&mem, [0; 32], b"first");
    let (a, w) = t::update(&signer, &feed, 0, first);
    mem.soc(a, w);
    upload_all(&from, &mem, signer.address()).await;

    let r = crate::bzz_copy::run(from.clone(), to.clone(), batch, manifest, false)
        .await
        .unwrap();
    assert_eq!(r.feed, Some((0, first)));
    assert!(r.copied > 5);
    let path = format!("bzz/{}/", hex::encode(manifest));
    assert_eq!(bzz_get(&to, &path).await.2, b"first");
    let again = crate::bzz_copy::run(from.clone(), to.clone(), batch, manifest, false)
        .await
        .unwrap();
    assert_eq!(again.copied, 0);

    // Two releases later: both updates arrive, each with its site.
    let mem2 = t::Mem::default();
    let second = t::site(&mem2, [0; 32], b"second");
    let third = t::site(&mem2, [0; 32], b"third");
    for (i, s) in [(1, second), (2, third)] {
        let (a, w) = t::update(&signer, &feed, i, s);
        mem2.soc(a, w);
    }
    upload_all(&from, &mem2, signer.address()).await;
    let r = crate::bzz_copy::run(from.clone(), to.clone(), batch, manifest, false)
        .await
        .unwrap();
    assert_eq!(r.feed, Some((2, third)));
    let (_, h, body) = bzz_get(&to, &path).await;
    assert_eq!(
        (body.as_slice(), &h["swarm-feed-index"]),
        (
            &b"third"[..],
            &"0000000000000002".parse::<HeaderValue>().unwrap()
        )
    );
    assert!(
        to.get_chunk_if_any(&feed.address(1))
            .await
            .unwrap()
            .is_some()
    );
    // The intermediate update's content came along: the target never showed an update
    // whose content it lacked.
    assert_eq!(
        bzz_get(&to, &format!("bzz/{}/", hex::encode(second)))
            .await
            .2,
        b"second"
    );
}

#[tokio::test]
async fn bzz_redirects_directories_serves_the_error_document_and_reads_v2_updates() {
    use crate::swarm::bzz::{Feed, tests as t};
    let dir = tempdir();
    let (bee, _app) = start(options(dir.to_path_buf())).await;
    let mem = t::Mem::default();
    let leaf = |data: &[u8]| {
        let f = mem.file(data);
        mem.file(&t::node_bytes([0; 32], Some(f), &[]))
    };
    let slash = mem.file(&t::node_bytes([0; 32], None, &[]));
    let docs = mem.file(&t::node_bytes(
        [0; 32],
        None,
        &[(0x02, b"index.html", leaf(b"docs index"), "")],
    ));
    // 70 more files, so that the root node spans two chunks and its root chunk is an
    // intermediate one (what a v2 update must then wrap).
    let extra: Vec<(Vec<u8>, B256)> = (0..70u8)
        .map(|i| {
            (
                vec![
                    b'A' + i % 26 + if i >= 26 { 0x20 } else { 0 },
                    b'0' + i / 52,
                    b'.',
                    b't',
                ],
                leaf(&[i]),
            )
        })
        .filter(|(n, _)| n[0].is_ascii_alphabetic())
        .collect();
    let mut forks: Vec<(u8, &[u8], B256, &str)> = vec![
        (
            0x02,
            b"/",
            slash,
            r#"{"website-index-document":"index.html","website-error-document":"404.html"}"#,
        ),
        (0x02, b"404.html", leaf(b"not here"), ""),
        (0x04, b"docs/", docs, ""),
    ];
    let mut seen = std::collections::HashSet::from(*b"/4d");
    for (n, r) in &extra {
        if seen.insert(n[0]) {
            forks.push((0x02, n.as_slice(), *r, r#"{"Content-Type":"text/plain"}"#));
        }
    }
    let node = t::node_bytes([0; 32], None, &forks);
    assert!(node.len() > CHUNK_SIZE, "root node of {} bytes", node.len());
    let root = mem.file(&node);
    let site = hex::encode(root);
    upload_all(&bee, &mem, Address::ZERO).await;

    let (code, h, _) = bzz_get(&bee, &format!("bzz/{site}/docs")).await;
    assert_eq!((code, h["location"].to_str().unwrap()), (308, "./docs/"));
    let (code, h, _) = bzz_get(&bee, &format!("bzz/{site}/docs?v=3")).await;
    assert_eq!(
        (code, h["location"].to_str().unwrap()),
        (308, "./docs/?v=3")
    );
    assert_eq!(relative_segment("caf\u{e9}:x y"), "./caf%C3%A9%3Ax%20y");
    let (code, _, body) = bzz_get(&bee, &format!("bzz/{site}/docs/")).await;
    assert_eq!((code, body.as_slice()), (200, &b"docs index"[..]));
    // Bee 2.8.3 serves the error document with 200.
    let (code, h, body) = bzz_get(&bee, &format!("bzz/{site}/nothere")).await;
    assert_eq!((code, body.as_slice()), (200, &b"not here"[..]));
    assert_eq!(h["content-type"], "text/html; charset=utf-8");

    // A v2 update wraps the site's root chunk, an intermediate one here.
    let signer = PrivateKeySigner::random();
    let feed = Feed {
        owner: signer.address(),
        topic: alloy::primitives::keccak256("v2"),
    };
    let manifest = t::feed_manifest(&mem, &feed);
    let root_chunk = mem.0.lock().unwrap()[&root].clone();
    assert!(u64::from_le_bytes(root_chunk[..8].try_into().unwrap()) > CHUNK_SIZE as u64);
    let id = feed.identifier(0);
    let sig = alloy::signers::SignerSync::sign_message_sync(
        &signer,
        soc::signing_digest(&id, &root).as_slice(),
    )
    .unwrap();
    let mut wire = id.to_vec();
    wire.extend_from_slice(&sig.as_bytes());
    wire.extend_from_slice(&root_chunk);
    mem.soc(feed.address(0), wire);
    // The site's own root chunk is left out: only the update carries it.
    let d2 = tempdir();
    let (other, _) = start(options(d2.to_path_buf())).await;
    let copy = t::Mem::default();
    for (a, w) in mem.0.lock().unwrap().iter().filter(|(a, _)| **a != root) {
        copy.0.lock().unwrap().insert(*a, w.clone());
    }
    upload_all(&other, &copy, signer.address()).await;
    let (code, h, body) = bzz_get(&other, &format!("bzz/{}/docs/", hex::encode(manifest))).await;
    assert_eq!((code, body.as_slice()), (200, &b"docs index"[..]));
    assert_eq!(h["swarm-feed-resolved-version"], "v2");

    // bzz-copy takes it over too, from Wasp to Wasp.
    let d3 = tempdir();
    let (third, _) = start(options(d3.to_path_buf())).await;
    let batch = third.usable_batch().await.unwrap();
    let r = crate::bzz_copy::run(other.clone(), third.clone(), batch, manifest, false)
        .await
        .unwrap();
    assert_eq!(r.feed, Some((0, root)));
    let (code, _, body) = bzz_get(&third, &format!("bzz/{}/404.html", hex::encode(manifest))).await;
    assert_eq!((code, body.as_slice()), (200, &b"not here"[..]));
}

#[tokio::test]
async fn bzz_copy_refuses_a_mutable_batch() {
    let (d1, d2) = (tempdir(), tempdir());
    let (from, _) = start(options(d1.to_path_buf())).await;
    let (to, _) = start(options(d2.to_path_buf())).await;
    let (code, v) = raw(
        &to,
        reqwest::Method::POST,
        "stamps/100000000000/20",
        &[("immutable", "false")],
        vec![],
    )
    .await;
    assert_eq!(code, 201);
    let mutable: B256 = v["batchID"].as_str().unwrap().parse().unwrap();
    let mem = crate::swarm::bzz::tests::Mem::default();
    let site = crate::swarm::bzz::tests::site(&mem, [0; 32], b"x");
    upload_all(&from, &mem, Address::ZERO).await;
    let e = crate::bzz_copy::run(from, to, mutable, site, false)
        .await
        .unwrap_err();
    assert!(format!("{e:#}").contains("mutable"), "{e:#}");
}

#[tokio::test]
async fn bzz_copy_takes_parities_and_skips_older_content_the_source_lost() {
    use crate::swarm::bzz::{Feed, tests as t};
    let (d1, d2) = (tempdir(), tempdir());
    let (from, _) = start(options(d1.to_path_buf())).await;
    let (to, _) = start(options(d2.to_path_buf())).await;
    let batch = to.usable_batch().await.unwrap();
    let mem = t::Mem::default();
    // An erasure-coded file in a site, one of its parities lost on the source.
    let data: Vec<u8> = (0..(119 * 4096 + 9000)).map(|i| (i % 251) as u8).collect();
    let (file, parities) = t::coded_file(&mem, &data);
    mem.0.lock().unwrap().remove(&parities[0]);
    let slash = mem.file(&t::node_bytes([0; 32], None, &[]));
    let leaf = mem.file(&t::node_bytes([0; 32], Some(file), &[]));
    let site = mem.file(&t::node_bytes(
        [0; 32],
        None,
        &[
            (0x02, b"/", slash, r#"{"website-index-document":"big.bin"}"#),
            (0x02, b"big.bin", leaf, ""),
        ],
    ));
    let signer = PrivateKeySigner::random();
    let feed = Feed {
        owner: signer.address(),
        topic: alloy::primitives::keccak256("lost"),
    };
    let manifest = t::feed_manifest(&mem, &feed);
    // Update 0 names a release the source no longer has; update 1 the site.
    for (i, s) in [(0, B256::repeat_byte(0xee)), (1, site)] {
        let (a, w) = t::update(&signer, &feed, i, s);
        mem.soc(a, w);
    }
    upload_all(&from, &mem, signer.address()).await;

    let r = crate::bzz_copy::run(from.clone(), to.clone(), batch, manifest, false)
        .await
        .unwrap();
    assert_eq!(r.feed, Some((1, site)));
    assert_eq!(r.parities_missing, 1);
    for p in &parities[1..] {
        assert!(to.get_chunk_if_any(p).await.unwrap().is_some());
    }
    let (code, _, body) = bzz_get(&to, &format!("bzz/{}/", hex::encode(manifest))).await;
    assert_eq!((code, body.len()), (200, data.len()));
    assert_eq!(body, data);
    // /bytes reads an erasure-coded file too.
    let (code, _, body) = bzz_get(&to, &format!("bytes/{}", hex::encode(file))).await;
    assert_eq!((code, body == data), (200, true));
    assert!(
        to.get_chunk_if_any(&feed.address(0))
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn bzz_serves_no_error_document_for_an_empty_path() {
    use crate::swarm::bzz::tests as t;
    let dir = tempdir();
    let (bee, _app) = start(options(dir.to_path_buf())).await;
    let mem = t::Mem::default();
    let slash = mem.file(&t::node_bytes([0; 32], None, &[]));
    let err = mem.file(b"err page");
    let err = mem.file(&t::node_bytes([0; 32], Some(err), &[]));
    let site = mem.file(&t::node_bytes(
        [0; 32],
        None,
        &[
            (
                0x02,
                b"/",
                slash,
                r#"{"website-error-document":"404.html"}"#,
            ),
            (0x02, b"404.html", err, ""),
        ],
    ));
    upload_all(&bee, &mem, Address::ZERO).await;
    let site = hex::encode(site);
    // As Bee 2.8.3 answers (bee-factory, 2026-12-15).
    assert_eq!(bzz_get(&bee, &format!("bzz/{site}/")).await.0, 404);
    let (code, _, body) = bzz_get(&bee, &format!("bzz/{site}/x")).await;
    assert_eq!((code, body.as_slice()), (200, &b"err page"[..]));
    let (code, h, _) = bzz_get(&bee, &format!("bzz/{site}?v=2")).await;
    assert_eq!(
        (code, h["location"].to_str().unwrap()),
        (308, format!("{site}/?v=2").as_str())
    );
}

#[tokio::test]
async fn bzz_copy_newest_only_stores_every_update_and_the_newest_content() {
    use crate::swarm::bzz::{Feed, tests as t};
    let (d1, d2) = (tempdir(), tempdir());
    let (from, _) = start(options(d1.to_path_buf())).await;
    let (to, _) = start(options(d2.to_path_buf())).await;
    let batch = to.usable_batch().await.unwrap();
    let signer = PrivateKeySigner::random();
    let feed = Feed {
        owner: signer.address(),
        topic: alloy::primitives::keccak256("newest"),
    };
    let mem = t::Mem::default();
    let manifest = t::feed_manifest(&mem, &feed);
    let old = t::site(&mem, [0; 32], b"old");
    let new = t::site(&mem, [0; 32], b"new");
    for (i, s) in [(0, old), (1, new)] {
        let (a, w) = t::update(&signer, &feed, i, s);
        mem.soc(a, w);
    }
    upload_all(&from, &mem, signer.address()).await;
    let r = crate::bzz_copy::run(from, to.clone(), batch, manifest, true)
        .await
        .unwrap();
    assert_eq!(r.feed, Some((1, new)));
    assert!(
        to.get_chunk_if_any(&feed.address(0))
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(
        bzz_get(&to, &format!("bzz/{}/", hex::encode(manifest)))
            .await
            .2,
        b"new"
    );
    assert_eq!(
        bzz_get(&to, &format!("bzz/{}/", hex::encode(old))).await.0,
        404
    );
    // On a manifest that names no feed, the flag changes nothing.
    let mem2 = t::Mem::default();
    let plain = t::site(&mem2, [0; 32], b"plain");
    let (d3, d4) = (tempdir(), tempdir());
    let (from2, _) = start(options(d3.to_path_buf())).await;
    let (to2, _) = start(options(d4.to_path_buf())).await;
    upload_all(&from2, &mem2, Address::ZERO).await;
    let b2 = to2.usable_batch().await.unwrap();
    crate::bzz_copy::run(from2, to2.clone(), b2, plain, true)
        .await
        .unwrap();
    assert_eq!(
        bzz_get(&to2, &format!("bzz/{}/", hex::encode(plain)))
            .await
            .2,
        b"plain"
    );
}

#[tokio::test]
async fn bzz_copy_stops_on_a_node_error_in_an_older_release_and_stores_no_update() {
    use crate::swarm::bzz::{Feed, tests as t};
    let (d1, d2) = (tempdir(), tempdir());
    let (from, _) = start(options(d1.to_path_buf())).await;
    let (to, _) = start(options(d2.to_path_buf())).await;
    let batch = to.usable_batch().await.unwrap();
    let signer = PrivateKeySigner::random();
    let feed = Feed {
        owner: signer.address(),
        topic: alloy::primitives::keccak256("stop"),
    };
    let mem = t::Mem::default();
    let manifest = t::feed_manifest(&mem, &feed);
    // Release 0 names a file at the address of a SOC the source holds: the source answers
    // bytes that do not hash to it, a node error (Stop), not a missing chunk.
    let slash = mem.file(&t::node_bytes([0; 32], None, &[]));
    let leaf = mem.file(&t::node_bytes([0; 32], Some(feed.address(1)), &[]));
    let broken = mem.file(&t::node_bytes(
        [0; 32],
        None,
        &[
            (0x02, b"/", slash, r#"{"website-index-document":"f"}"#),
            (0x02, b"f", leaf, ""),
        ],
    ));
    let good = t::site(&mem, [0; 32], b"good");
    for (i, s) in [(0, broken), (1, good)] {
        let (a, w) = t::update(&signer, &feed, i, s);
        mem.soc(a, w);
    }
    upload_all(&from, &mem, signer.address()).await;

    let e = crate::bzz_copy::run(from.clone(), to.clone(), batch, manifest, false)
        .await
        .unwrap_err();
    assert!(format!("{e:#}").contains("copying feed update 0"), "{e:#}");
    for i in 0..2 {
        assert!(
            to.get_chunk_if_any(&feed.address(i))
                .await
                .unwrap()
                .is_none()
        );
    }
    // --newest-only gets past it.
    let r = crate::bzz_copy::run(from, to.clone(), batch, manifest, true)
        .await
        .unwrap();
    assert_eq!(r.feed, Some((1, good)));
    assert_eq!(
        bzz_get(&to, &format!("bzz/{}/", hex::encode(manifest)))
            .await
            .2,
        b"good"
    );
}

#[tokio::test]
async fn bzz_copy_copies_a_chunk_damaged_on_the_target_again() {
    use crate::swarm::bzz::tests as t;
    let (d1, d2) = (tempdir(), tempdir());
    let (from, _) = start(options(d1.to_path_buf())).await;
    let (to, app) = start(options(d2.to_path_buf())).await;
    let batch = to.usable_batch().await.unwrap();
    let mem = t::Mem::default();
    let site = t::site(&mem, [0; 32], b"intact");
    upload_all(&from, &mem, Address::ZERO).await;
    crate::bzz_copy::run(from.clone(), to.clone(), batch, site, false)
        .await
        .unwrap();
    // Damage the index file's leaf on the target: other bytes under its address.
    let html = mem.file(b"intact");
    app.store
        .put::<std::io::Error>(&html, 0, &chunk_wire(6, b"broken"), || Ok(true), || {})
        .unwrap();
    assert_eq!(
        bzz_get(&to, &format!("bzz/{}/", hex::encode(site))).await.0,
        404
    );
    let r = crate::bzz_copy::run(from.clone(), to.clone(), batch, site, false)
        .await
        .unwrap();
    assert_eq!(r.copied, 1);
    let (code, _, body) = bzz_get(&to, &format!("bzz/{}/", hex::encode(site))).await;
    assert_eq!((code, body.as_slice()), (200, &b"intact"[..]));
    // The same leaf padded with zeros: it hashes to the address (the BMT pads), but its span
    // and payload disagree, which readers refuse.
    let mut padded = b"intact".to_vec();
    padded.resize(64, 0);
    app.store
        .put::<std::io::Error>(&html, 0, &chunk_wire(6, &padded), || Ok(true), || {})
        .unwrap();
    assert_ne!(
        bzz_get(&to, &format!("bzz/{}/", hex::encode(site))).await.0,
        200
    );
    let r = crate::bzz_copy::run(from.clone(), to.clone(), batch, site, false)
        .await
        .unwrap();
    assert_eq!(r.copied, 1);
    let (code, _, body) = bzz_get(&to, &format!("bzz/{}/", hex::encode(site))).await;
    assert_eq!((code, body.as_slice()), (200, &b"intact"[..]));
    // Nothing left to repair: a run copies nothing.
    let r = crate::bzz_copy::run(from, to.clone(), batch, site, false)
        .await
        .unwrap();
    assert_eq!(r.copied, 0);
    // Damaged on the target and not on the source: a missing chunk (here, in the only release,
    // the run fails; an older release would be skipped and listed).
    let d3 = tempdir();
    let (empty, _) = start(options(d3.to_path_buf())).await;
    app.store
        .put::<std::io::Error>(&html, 0, &chunk_wire(6, b"broken"), || Ok(true), || {})
        .unwrap();
    let e = crate::bzz_copy::run(empty.clone(), to.clone(), batch, site, false)
        .await
        .unwrap_err();
    assert!(crate::swarm::bzz::is_missing(&e), "{e:#}");
    assert!(
        format!("{e:#}").contains("damaged on the target and not on the source"),
        "{e:#}"
    );
    // Padded (it hashes) and not on the source: kept as it is, which the walk then refuses
    // as content (no stop: there is nothing to retry).
    app.store
        .put::<std::io::Error>(&html, 0, &chunk_wire(6, &padded), || Ok(true), || {})
        .unwrap();
    let e = crate::bzz_copy::run(empty, to, batch, site, false)
        .await
        .unwrap_err();
    assert!(format!("{e:#}").contains("states span 6"), "{e:#}");
}

#[tokio::test]
async fn bzz_copy_skips_and_lists_older_releases_with_a_chunk_on_neither_node() {
    use crate::swarm::bzz::{Feed, tests as t};
    let (d1, d2) = (tempdir(), tempdir());
    let (from, _) = start(options(d1.to_path_buf())).await;
    let (to, _) = start(options(d2.to_path_buf())).await;
    let batch = to.usable_batch().await.unwrap();
    let signer = PrivateKeySigner::random();
    let feed = Feed {
        owner: signer.address(),
        topic: alloy::primitives::keccak256("partly"),
    };
    let mem = t::Mem::default();
    let manifest = t::feed_manifest(&mem, &feed);
    // Release 0 lacks its index file on the source; release 1 is gone entirely; release 2 is
    // whole.
    let partial = t::site(&mem, [0; 32], b"partial");
    let html = mem.file(b"partial");
    let good = t::site(&mem, [0; 32], b"good");
    for (i, s) in [(0, partial), (1, B256::repeat_byte(0xee)), (2, good)] {
        let (a, w) = t::update(&signer, &feed, i, s);
        mem.soc(a, w);
    }
    mem.0.lock().unwrap().remove(&html);
    upload_all(&from, &mem, signer.address()).await;
    let r = crate::bzz_copy::run(from, to.clone(), batch, manifest, false)
        .await
        .unwrap();
    assert_eq!((r.feed, r.releases_skipped), (Some((2, good)), vec![0, 1]));
    for i in 0..3 {
        assert!(
            to.get_chunk_if_any(&feed.address(i))
                .await
                .unwrap()
                .is_some()
        );
    }
    assert_eq!(
        bzz_get(&to, &format!("bzz/{}/", hex::encode(manifest)))
            .await
            .2,
        b"good"
    );
}

#[tokio::test]
async fn bzz_copy_copies_a_parity_damaged_on_the_target_again() {
    use crate::swarm::bzz::tests as t;
    let (d1, d2) = (tempdir(), tempdir());
    let (from, _) = start(options(d1.to_path_buf())).await;
    let (to, app) = start(options(d2.to_path_buf())).await;
    let batch = to.usable_batch().await.unwrap();
    let mem = t::Mem::default();
    let data: Vec<u8> = (0..(119 * 4096 + 5000)).map(|i| (i % 251) as u8).collect();
    let (file, parities) = t::coded_file(&mem, &data);
    let slash = mem.file(&t::node_bytes([0; 32], None, &[]));
    let leaf = mem.file(&t::node_bytes([0; 32], Some(file), &[]));
    let site = mem.file(&t::node_bytes(
        [0; 32],
        None,
        &[
            (0x02, b"/", slash, r#"{"website-index-document":"f"}"#),
            (0x02, b"f", leaf, ""),
        ],
    ));
    upload_all(&from, &mem, Address::ZERO).await;
    crate::bzz_copy::run(from.clone(), to.clone(), batch, site, false)
        .await
        .unwrap();
    app.store
        .put::<std::io::Error>(&parities[0], 0, &chunk_wire(4, b"junk"), || Ok(true), || {})
        .unwrap();
    let r = crate::bzz_copy::run(from, to.clone(), batch, site, false)
        .await
        .unwrap();
    assert_eq!((r.copied, r.parities_missing), (1, 0));
    let w = to.get_chunk_if_any(&parities[0]).await.unwrap().unwrap();
    assert_eq!(w, mem.0.lock().unwrap()[&parities[0]]);
}

#[tokio::test]
async fn bzz_copy_skips_an_older_release_damaged_on_the_target_and_gone_from_the_source() {
    use crate::swarm::bzz::{Feed, tests as t};
    let (d2, d3) = (tempdir(), tempdir());
    let (to, app) = start(options(d2.to_path_buf())).await;
    let batch = to.usable_batch().await.unwrap();
    let signer = PrivateKeySigner::random();
    let feed = Feed {
        owner: signer.address(),
        topic: alloy::primitives::keccak256("damaged"),
    };
    let mem = t::Mem::default();
    let manifest = t::feed_manifest(&mem, &feed);
    let old = t::site(&mem, [0; 32], b"old");
    let (a, w) = t::update(&signer, &feed, 0, old);
    mem.soc(a, w);
    // The target holds release 0's content, its index file damaged, but not its update yet.
    for (addr, wire) in mem.0.lock().unwrap().iter() {
        if *addr != feed.address(0) {
            app.store
                .put::<std::io::Error>(addr, 0, wire, || Ok(true), || {})
                .unwrap();
        }
    }
    let html = mem.file(b"old");
    app.store
        .put::<std::io::Error>(&html, 0, &chunk_wire(3, b"bad"), || Ok(true), || {})
        .unwrap();
    // A source with release 0's update and a newer release, but not release 0's index file.
    let (src, _) = start(options(d3.to_path_buf())).await;
    let mem2 = t::Mem::default();
    let new = t::site(&mem2, [0; 32], b"new");
    let (a, w) = t::update(&signer, &feed, 1, new);
    mem2.soc(a, w);
    let all = t::Mem::default();
    for (addr, wire) in mem
        .0
        .lock()
        .unwrap()
        .iter()
        .chain(mem2.0.lock().unwrap().iter())
    {
        if *addr != html {
            all.0.lock().unwrap().insert(*addr, wire.clone());
        }
    }
    upload_all(&src, &all, signer.address()).await;
    let r = crate::bzz_copy::run(src, to.clone(), batch, manifest, false)
        .await
        .unwrap();
    assert_eq!((r.feed, r.releases_skipped), (Some((1, new)), vec![0]));
    assert_eq!(
        bzz_get(&to, &format!("bzz/{}/", hex::encode(manifest)))
            .await
            .2,
        b"new"
    );
}

#[tokio::test]
async fn bzz_falls_back_to_the_name_for_a_content_type_that_is_no_header_value() {
    use crate::swarm::bzz::tests as t;
    let dir = tempdir();
    let (bee, _app) = start(options(dir.to_path_buf())).await;
    let mem = t::Mem::default();
    let slash = mem.file(&t::node_bytes([0; 32], None, &[]));
    let f = mem.file(b"body{}");
    let leaf = mem.file(&t::node_bytes([0; 32], Some(f), &[]));
    let site = mem.file(&t::node_bytes(
        [0; 32],
        None,
        &[
            (0x02, b"/", slash, ""),
            (
                0x02,
                b"a.css",
                leaf,
                "{\"Content-Type\":\"text/css\\u0001\"}",
            ),
        ],
    ));
    upload_all(&bee, &mem, Address::ZERO).await;
    let (code, h, _) = bzz_get(&bee, &format!("bzz/{}/a.css", hex::encode(site))).await;
    assert_eq!(
        (code, &h["content-type"]),
        (
            200,
            &"text/css; charset=utf-8".parse::<HeaderValue>().unwrap()
        )
    );
}

#[tokio::test]
async fn bzz_copy_stores_a_newest_feed_update_damaged_on_the_target_again() {
    use crate::swarm::bzz::{Feed, tests as t};
    let (d1, d2) = (tempdir(), tempdir());
    let (from, _) = start(options(d1.to_path_buf())).await;
    let (to, app) = start(options(d2.to_path_buf())).await;
    let batch = to.usable_batch().await.unwrap();
    let signer = PrivateKeySigner::random();
    let feed = Feed {
        owner: signer.address(),
        topic: alloy::primitives::keccak256("soc"),
    };
    let mem = t::Mem::default();
    let manifest = t::feed_manifest(&mem, &feed);
    let site = t::site(&mem, [0; 32], b"site");
    let (a, w) = t::update(&signer, &feed, 0, site);
    mem.soc(a, w.clone());
    upload_all(&from, &mem, signer.address()).await;
    crate::bzz_copy::run(from.clone(), to.clone(), batch, manifest, false)
        .await
        .unwrap();
    // Flip a byte of the update's payload on the target.
    let mut bad = w.clone();
    *bad.last_mut().unwrap() ^= 1;
    app.store
        .put::<std::io::Error>(&a, 0, &bad, || Ok(true), || {})
        .unwrap();
    assert_eq!(
        bzz_get(&to, &format!("bzz/{}/", hex::encode(manifest)))
            .await
            .0,
        404
    );
    let r = crate::bzz_copy::run(from.clone(), to.clone(), batch, manifest, false)
        .await
        .unwrap();
    assert_eq!(r.copied, 1);
    assert_eq!(
        bzz_get(&to, &format!("bzz/{}/", hex::encode(manifest)))
            .await
            .2,
        b"site"
    );
    // An update the owner signed differently (another timestamp) is valid: kept.
    let mut payload = 1_800_000_000u64.to_be_bytes().to_vec();
    payload.extend_from_slice(site.as_slice());
    let other = soc::sign(&signer, feed.identifier(0), payload)
        .unwrap()
        .wire();
    app.store
        .put::<std::io::Error>(&a, 0, &other, || Ok(true), || {})
        .unwrap();
    let r = crate::bzz_copy::run(from, to.clone(), batch, manifest, false)
        .await
        .unwrap();
    assert_eq!(r.copied, 0);
    assert_eq!(to.get_chunk_if_any(&a).await.unwrap().unwrap(), other);
}

#[tokio::test]
async fn bzz_copy_repairs_a_held_feed_update_also_when_the_source_is_ahead() {
    use crate::swarm::bzz::{Feed, tests as t};
    let (d1, d2) = (tempdir(), tempdir());
    let (from, _) = start(options(d1.to_path_buf())).await;
    let (to, app) = start(options(d2.to_path_buf())).await;
    let batch = to.usable_batch().await.unwrap();
    let signer = PrivateKeySigner::random();
    let feed = Feed {
        owner: signer.address(),
        topic: alloy::primitives::keccak256("ahead"),
    };
    let mem = t::Mem::default();
    let manifest = t::feed_manifest(&mem, &feed);
    let old = t::site(&mem, [0; 32], b"old");
    let (a0, w0) = t::update(&signer, &feed, 0, old);
    mem.soc(a0, w0.clone());
    upload_all(&from, &mem, signer.address()).await;
    crate::bzz_copy::run(from.clone(), to.clone(), batch, manifest, false)
        .await
        .unwrap();
    let mut bad = w0.clone();
    *bad.last_mut().unwrap() ^= 1;
    app.store
        .put::<std::io::Error>(&a0, 0, &bad, || Ok(true), || {})
        .unwrap();
    // The source moves on to release 1.
    let mem2 = t::Mem::default();
    let new = t::site(&mem2, [0; 32], b"new");
    let (a1, w1) = t::update(&signer, &feed, 1, new);
    mem2.soc(a1, w1);
    upload_all(&from, &mem2, signer.address()).await;
    let r = crate::bzz_copy::run(from, to.clone(), batch, manifest, false)
        .await
        .unwrap();
    assert_eq!(r.feed, Some((1, new)));
    assert_eq!(to.get_chunk_if_any(&a0).await.unwrap().unwrap(), w0);
    assert_eq!(
        bzz_get(&to, &format!("bzz/{}/", hex::encode(manifest)))
            .await
            .2,
        b"new"
    );
}

#[tokio::test]
async fn site_publish_stages_a_site_and_its_feed_on_wasp() {
    use crate::site_publish;
    let (data, site_dir) = (tempdir(), tempdir());
    let (bee, _app) = start(options(data.to_path_buf())).await;
    let batch = bee.usable_batch().await.unwrap();
    std::fs::create_dir_all(site_dir.join("v/1")).unwrap();
    std::fs::write(site_dir.join("index.html"), b"<html>one</html>").unwrap();
    std::fs::write(site_dir.join("v/1/m.wasm"), vec![5u8; 9000]).unwrap();
    let key = PrivateKeySigner::random();
    let topic = "eth2swarm-webapp-staging";

    let one = site_publish::build(&site_dir, "index.html", None).unwrap();
    let r = site_publish::publish(&bee, batch, &one, Some((&key, topic)))
        .await
        .unwrap();
    let (manifest, index, written) = r.feed.unwrap();
    assert_eq!((index, written), (0, true));
    let feed_path = format!("bzz/{}/", hex::encode(manifest));
    let (code, h, body) = bzz_get(&bee, &feed_path).await;
    assert_eq!((code, body.as_slice()), (200, &b"<html>one</html>"[..]));
    assert_eq!(h["content-type"], "text/html; charset=utf-8");
    assert_eq!(h["swarm-feed-index"], "0000000000000000");
    let (code, h, body) = bzz_get(&bee, &format!("{feed_path}v/1/m.wasm")).await;
    assert_eq!((code, body.len()), (200, 9000));
    assert_eq!(h["content-type"], "application/wasm");
    // The site under its own reference too.
    let (code, _, body) = bzz_get(&bee, &format!("bzz/{}/", hex::encode(one.reference))).await;
    assert_eq!((code, body.as_slice()), (200, &b"<html>one</html>"[..]));

    // A rerun writes no second update.
    let again = site_publish::publish(&bee, batch, &one, Some((&key, topic)))
        .await
        .unwrap();
    assert_eq!(again.feed, Some((manifest, 0, false)));

    // A new release is the next update, and the feed serves it.
    std::fs::write(site_dir.join("index.html"), b"<html>two</html>").unwrap();
    let two = site_publish::build(&site_dir, "index.html", None).unwrap();
    assert_ne!(two.reference, one.reference);
    let r = site_publish::publish(&bee, batch, &two, Some((&key, topic)))
        .await
        .unwrap();
    assert_eq!(r.feed, Some((manifest, 1, true)));
    let (code, h, body) = bzz_get(&bee, &feed_path).await;
    assert_eq!((code, body.as_slice()), (200, &b"<html>two</html>"[..]));
    assert_eq!(h["swarm-feed-index"], "0000000000000001");

    // Without a feed, the site alone.
    let r = site_publish::publish(&bee, batch, &two, None)
        .await
        .unwrap();
    assert!(r.feed.is_none());
    // A batch the node does not know is refused before anything is uploaded.
    assert!(
        site_publish::publish(&bee, B256::repeat_byte(7), &two, None)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn site_publish_writes_a_feed_only_on_a_test_stack() {
    use crate::site_publish;
    let (data, site_dir) = (tempdir(), tempdir());
    let (bee, _app) = start(Options {
        chain_id: 100,
        ..options(data.to_path_buf())
    })
    .await;
    let batch = bee.usable_batch().await.unwrap();
    std::fs::write(site_dir.join("index.html"), b"<html>x</html>").unwrap();
    let site = site_publish::build(&site_dir, "index.html", None).unwrap();
    let key = PrivateKeySigner::random();
    let err = site_publish::publish(&bee, batch, &site, Some((&key, "t")))
        .await
        .unwrap_err();
    assert!(format!("{err:#}").contains("chain 100"), "{err:#}");
    // Nothing was uploaded before the refusal.
    let (code, _, _) = bzz_get(&bee, &format!("bzz/{}/", hex::encode(site.reference))).await;
    assert_eq!(code, 404);
    // The site alone goes to any node.
    site_publish::publish(&bee, batch, &site, None)
        .await
        .unwrap();
    let (code, _, _) = bzz_get(&bee, &format!("bzz/{}/", hex::encode(site.reference))).await;
    assert_eq!(code, 200);
}

async fn home_page(bee: &Bee) -> String {
    let resp = reqwest::Client::new()
        .get(bee.base_url().clone())
        .header("accept", "text/html")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    resp.text().await.unwrap()
}

#[tokio::test]
async fn the_home_page_links_the_newest_webapp_release() {
    use crate::swarm::bzz::{Feed, tests as t};
    let mem = t::Mem::default();
    let signer = PrivateKeySigner::random();
    let feed = Feed {
        owner: signer.address(),
        topic: alloy::primitives::keccak256("app"),
    };
    let manifest = t::feed_manifest(&mem, &feed);
    let dir = tempdir();
    let (bee, app) = start(Options {
        webapp_feed: vec![B256::ZERO, manifest],
        ..options(dir.to_path_buf())
    })
    .await;
    let link = format!("href=\"bzz/{}/\"", hex::encode(manifest));
    // Neither the manifest, nor (then) an update of the feed.
    for _ in 0..2 {
        let html = home_page(&bee).await;
        assert_eq!(html.matches("holds no release").count(), 2, "{html}");
        assert!(!html.contains(&link));
        upload_all(&bee, &mem, signer.address()).await;
    }
    for (i, version) in ["1.2.3", "1.3.0"].into_iter().enumerate() {
        let index = format!(
            r#"<script type="application/json" id="e2s-release">{{"version": "{version}", "commit": null}}</script>"#
        );
        let site = t::site(&mem, [0; 32], index.as_bytes());
        let (a, w) = t::update(&signer, &feed, i as u64, site);
        mem.soc(a, w);
        upload_all(&bee, &mem, signer.address()).await;
        let html = home_page(&serve(&app, true).await).await;
        assert!(html.contains(&link), "{html}");
        assert!(html.contains(&format!("version {version}")), "{html}");
        assert!(html.contains(&format!("update {i},")), "{html}");
        // Each feed has its line.
        assert_eq!(html.matches("holds no release").count(), 1, "{html}");
        assert_eq!(
            bzz_get(&bee, &format!("bzz/{}/", hex::encode(manifest)))
                .await
                .2,
            index.as_bytes()
        );
    }
    // An update whose site is not there: no link that would answer 404.
    let (a, w) = t::update(&signer, &feed, 2, B256::repeat_byte(5));
    mem.soc(a, w);
    upload_all(&bee, &mem, signer.address()).await;
    let html = home_page(&bee).await;
    assert!(
        html.contains("cannot be read") && !html.contains(&link),
        "{html}"
    );
    let path = format!("bzz/{}/", hex::encode(manifest));
    assert_eq!(bzz_get(&bee, &path).await.0, 404);
}

#[tokio::test]
async fn the_home_page_shows_the_batches_to_a_browser_only() {
    let dir = tempdir();
    let (bee, app) = start(options(dir.to_path_buf())).await;
    let batch = bee.default_batch("test").await.unwrap();
    bee.upload_chunk(&batch, chunk_wire(5, b"hello"))
        .await
        .unwrap();
    // A label is whatever the buyer sent.
    let (code, _) = raw(
        &bee,
        reqwest::Method::POST,
        "stamps/500000000/18?label=%3Cimg%20src%3Dx%3E",
        &[],
        vec![],
    )
    .await;
    assert_eq!(code, 201);
    // On the read-only listener too.
    for bee in [&bee, &serve(&app, true).await] {
        let resp = reqwest::Client::new()
            .get(bee.base_url().clone())
            .header("accept", "text/html,application/xhtml+xml;q=0.9,*/*;q=0.8")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        assert_eq!(resp.headers()["content-type"], "text/html; charset=utf-8");
        assert_eq!(resp.headers()["vary"], "Accept");
        let policy = resp.headers()["content-security-policy"].to_str().unwrap();
        assert!(policy.starts_with("default-src 'none'"), "{policy}");
        let html = resp.text().await.unwrap();
        assert!(html.contains("Postage batches (2)"), "{html}");
        assert!(html.contains(&format!("href=\"stamps/{}\"", hex::encode(batch))));
        assert!(html.contains("1 of 16"), "{html}");
        assert!(html.contains("&lt;img src=x&gt;") && !html.contains("<img"));
        // Any other client gets Bee's line, and nothing is posted here.
        let (code, body) = raw(bee, reqwest::Method::GET, "", &[], vec![]).await;
        assert_eq!((code, body), (200, json!("Ethereum Swarm Bee\n")));
        let (code, _) = raw(bee, reqwest::Method::POST, "", &[], vec![]).await;
        assert_eq!(code, 405);
    }
}
