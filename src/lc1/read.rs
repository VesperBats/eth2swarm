//! Reading lc1 records back from Swarm, and `lc1-check`: the walk a reader makes
//! ([docs/lc1.md](../../docs/lc1.md), *What a reader does with it*).

use alloy::primitives::{Address, B256};
use anyhow::{Context, Result, bail, ensure};

use super::record::{Kind, Object, Record, SummariesProof, identifier, object_max};
use super::source::ChainSpec;
use super::verify::Verifier;
use crate::swarm::bee::Bee;
use crate::swarm::file::read_leaves;
use crate::swarm::soc::{self, soc_address};
use ethswarm_verify::lc1::batches::BatchList;
use ethswarm_verify::lc1::postage::StorageProof;
use ethswarm_verify::lc1::postage::stamp::{self, Funding};

/// How many epochs a reader steps back from the clock for a finality record.
pub const FINALITY_STEP_BACK: u64 = 8;

/// A record the Bee node does not have (404, or Bee 2.8.3's 500 `read chunk failed`, see
/// [`Bee::get_chunk_if_any`]): not written yet, or not reachable from that node, which Bee
/// does not tell apart. Any other failure is the node's or the record's.
#[derive(Debug)]
pub struct Missing(String);

impl std::fmt::Display for Missing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Missing {}

/// Reads one publisher's lc1 records on one chain, checking signatures and identities.
#[derive(Clone)]
pub struct Reader {
    pub bee: Bee,
    pub owner: Address,
    pub chain_id: u64,
}

impl Reader {
    /// The record `kind`:`key`, its object fetched and checked against its reference and
    /// length. A record that cannot be fetched is a [`Missing`] error.
    pub async fn object(&self, kind: Kind, key: u64) -> Result<(Record, Vec<u8>)> {
        let id = identifier(self.chain_id, kind, key);
        let address = soc_address(&id, &self.owner);
        // A record not written yet is an expected miss: two attempts, not the default
        // backoff. The file leaves below are there once the record is.
        let raw = self
            .bee
            .clone()
            .with_retries(2)
            .get_chunk_if_any(&address)
            .await
            .with_context(|| format!("reading lc1 {}:{key}", kind.label()))?
            .ok_or_else(|| Missing(format!("lc1 {}:{key} is not there", kind.label())))?;
        let payload = soc::verify(&raw, &address, &self.owner)?;
        let record = Record::decode_expected(&payload, kind, key)?;
        let data = match &record.object {
            Object::Inline(data) => data.clone(),
            Object::File { reference, length } => {
                let max = object_max(kind);
                ensure!(
                    *length as usize <= max,
                    "lc1 {}:{key} names a file of {length} bytes, more than the {max} an \
                     object of its kind can have",
                    kind.label()
                );
                let mut data = Vec::with_capacity(*length as usize);
                let span = read_leaves(&self.bee, *reference, *length as u64, 4, &mut |leaf| {
                    data.extend_from_slice(&leaf);
                    Ok(())
                })
                .await
                .with_context(|| format!("reading the file of lc1 {}:{key}", kind.label()))?;
                ensure!(
                    span == *length as u64,
                    "lc1 {}:{key} names a file of {length} bytes, it has {span}",
                    kind.label()
                );
                data
            }
        };
        Ok((record, data))
    }
}

/// Checks that `record` names the fork its object was decoded by: the fork of `slot`, the
/// attested slot of an update (kinds 16, 17 and 19) or a bootstrap's header slot.
fn check_fork(spec: &ChainSpec, record: &Record, slot: u64) -> Result<()> {
    let expected = spec.fork_version_at(slot);
    ensure!(
        record.fork_version == expected,
        "lc1 {}:{} names fork version {}, its object is of slot {slot}, fork version {}",
        record.kind.label(),
        record.key,
        alloy::hex::encode(record.fork_version),
        alloy::hex::encode(expected)
    );
    Ok(())
}

/// What `lc1-check` found.
#[derive(Debug, Default)]
pub struct Walk {
    pub updates: u64,
    pub finality_epoch: Option<u64>,
    pub finalized_slot: u64,
    pub finalized_root: B256,
    pub summaries_period: Option<u64>,
    pub closed_periods: u64,
    pub bootstrap_slot: Option<u64>,
    /// `block_summary_root` of every verified `historical_summaries` entry, from Capella's
    /// period on: what blocks1's period records are checked against.
    pub block_summary_roots: Vec<B256>,
    /// The newest postage record that verified, with what it proves
    /// ([`CheckOptions::postage`]).
    pub postage: Option<(u64, Funding)>,
}

/// What `lc1-check` looks for beyond docs/lc1.md (docs/lc1-postage.md).
#[derive(Debug, Clone)]
pub struct CheckOptions {
    /// The publisher writes summaries records (not with `--lc1-no-summaries`): the
    /// summaries of the finalized header's period are checked. Without them, its bootstrap.
    pub summaries: bool,
    /// Postage batches: the newest postage record is read and must prove each of them.
    pub postage: Vec<B256>,
    /// The newest batch-list record is read too, and its batches must be proven by the
    /// postage record of its interval (docs/lc1-postage.md, *Batch lists*).
    pub postage_list: bool,
    /// Epochs between postage records; `None`, the chain's default (an hour).
    pub postage_interval: Option<u64>,
}

impl Default for CheckOptions {
    fn default() -> Self {
        CheckOptions {
            summaries: true,
            postage: Vec::new(),
            postage_list: false,
            postage_interval: None,
        }
    }
}

/// How many postage intervals a reader steps back from the clock's.
pub const POSTAGE_STEP_BACK: u64 = 2;

/// Walks from the anchor `(period, root)` to the newest finality record before the clock
/// slot `now_slot`, then checks the summaries and bootstrap records of its finalized
/// header's period.
pub async fn check(
    reader: &Reader,
    spec: &ChainSpec,
    anchor: (u64, B256),
    now_slot: u64,
    log: &mut dyn FnMut(String),
) -> Result<Walk> {
    check_with(
        reader,
        spec,
        anchor,
        now_slot,
        &CheckOptions::default(),
        log,
    )
    .await
}

/// [`check`], and what `options` asks for.
pub async fn check_with(
    reader: &Reader,
    spec: &ChainSpec,
    anchor: (u64, B256),
    now_slot: u64,
    options: &CheckOptions,
    log: &mut dyn FnMut(String),
) -> Result<Walk> {
    let (a, root) = anchor;
    let (record, bootstrap) = reader.object(Kind::Bootstrap, a).await?;
    let mut v = Verifier::from_bootstrap(spec, &root, &bootstrap)?;
    check_fork(spec, &record, v.finalized_slot())?;
    ensure!(
        v.period() == a,
        "the bootstrap of period {a} is for a block in period {}",
        v.period()
    );
    log(format!(
        "bootstrap {a}: block {root} at slot {}",
        v.finalized_slot()
    ));

    let now_period = spec.period_of(now_slot);
    // `update:<P − 1>` is written once the first epoch of `P` is over; one epoch more for
    // the publisher's retries and its upload.
    let grace_end = now_period * spec.slots_per_period() + 2 * spec.slots_per_epoch;
    let mut walk = Walk::default();
    for p in a..now_period {
        let found = async {
            let (record, update) = reader.object(Kind::Update, p).await?;
            let slot = v.apply_update(p, &update)?;
            check_fork(spec, &record, slot)?;
            anyhow::Ok(slot)
        };
        match found.await {
            Ok(slot) => {
                walk.updates += 1;
                log(format!("update {p}: attested slot {slot}"));
            }
            Err(e) if p + 1 == now_period && now_slot < grace_end && e.is::<Missing>() => {
                log(format!("update {p}: not due yet ({e:#})"));
                break;
            }
            Err(e) if p + 1 == now_period && e.is::<Missing>() => {
                return Err(e.context(format!("update:{p} is overdue")));
            }
            Err(e) => return Err(e),
        }
    }

    // The summaries are checked on the store as the period walk left it: the newest
    // finality record may rotate it to a committee that no longer verifies the records of
    // the period before.
    let mut walked = Verifier::restore(spec, &v.save())?;

    let now_epoch = spec.epoch_of(now_slot);
    // The newest finality record that verifies. One that is missing, wrong, or signed by
    // a committee the store does not hold yet (the last update not published), is
    // skipped with its reason.
    for e in (now_epoch.saturating_sub(FINALITY_STEP_BACK)..now_epoch).rev() {
        let found = async {
            let (record, update) = reader.object(Kind::Finality, e).await?;
            // Checked before the update reaches the store: a wrong record leaves no trace.
            let mut trial = Verifier::restore(spec, &v.save())?;
            let f = trial.apply_finality_of(e, now_slot, &update)?;
            check_fork(spec, &record, f.attested_slot)?;
            anyhow::Ok((f, trial))
        };
        match found.await {
            Ok((f, trial)) => {
                v = trial;
                log(format!(
                    "finality {e}: finalized slot {} (block {})",
                    f.finalized.slot, f.finalized_root
                ));
                walk.finality_epoch = Some(e);
                break;
            }
            Err(err) => log(format!("finality {e}: skipped, {err:#}")),
        }
    }
    if walk.finality_epoch.is_none() {
        bail!(
            "no finality record verifies in the {FINALITY_STEP_BACK} epochs before epoch \
             {now_epoch}: the publisher is behind, or see the reasons above"
        );
    }

    let (h, r) = v.finalized().context("the store has no finalized header")?;
    walk.finalized_slot = h.slot;
    walk.finalized_root = r;

    if !options.postage.is_empty() || options.postage_list {
        let interval = options.postage_interval.unwrap_or(spec.postage_interval());
        anyhow::ensure!(interval > 0, "a postage interval of 0 epochs");
        let mut batches = options.postage.clone();
        let mut list_at = None;
        if options.postage_list {
            let (h, list) = batch_list(reader, spec, now_slot, interval, log).await?;
            for b in &list.batches {
                log(format!(
                    "  listed {}: {}{}",
                    b.id,
                    b.label,
                    if b.rolling { " (rolling)" } else { "" }
                ));
                if !batches.contains(&b.id) {
                    batches.push(b.id);
                }
            }
            log(format!("  (from batches:{h})"));
            list_at = Some(h);
        }
        // As the app does: the list's own interval's record proves it, and a newer record
        // that may prove a newer list is passed over (docs/lc1-postage.md, *Batch lists*).
        // Batches named with --postage stay strict: a record that lacks one fails the check.
        let strict = if options.postage_list {
            &options.postage[..]
        } else {
            &batches[..]
        };
        let found = postage(
            reader, spec, &walked, now_slot, interval, &batches, strict, log,
        )
        .await?;
        if let Some(h) = list_at
            && found.0 < h
        {
            log(format!(
                "note: batches:{h} is newer than the postage record used (postage:{}): its own \
                 record was not found, did not verify, or did not prove every listed batch",
                found.0
            ));
        }
        walk.postage = Some(found);
    }

    let p = spec.period_of(h.slot);
    if !options.summaries {
        // Without summaries, the bootstrap of the finalized header's period stands alone:
        // a publisher writes it before any finality record that reaches the period.
        let (record, bootstrap) = reader.object(Kind::Bootstrap, p).await?;
        let (root, slot) = walked
            .bootstrap_of(p, &bootstrap)
            .with_context(|| format!("bootstrap:{p}"))?;
        check_fork(spec, &record, slot)?;
        log(format!(
            "bootstrap {p}: block {root} at slot {slot} (not proven without summaries: an \
             anchor candidate to compare with a beacon node you trust)"
        ));
        walk.bootstrap_slot = Some(slot);
        return Ok(walk);
    }

    // The summaries of the finalized header's period: a publisher writes them before any
    // finality record that reaches it, so a missing or wrong one fails the check. A Gloas
    // state's summaries record is not specified yet, and a publisher writes none.
    if spec.is_gloas(h.slot) {
        log("summaries: none for a Gloas state yet".to_string());
        return Ok(walk);
    }
    let (record, data) = reader.object(Kind::Summaries, p).await?;
    let proof = SummariesProof::decode(&data)?;
    let f = walked
        .check_summaries(p, &proof)
        .with_context(|| format!("summaries:{p}"))?;
    check_fork(spec, &record, f.attested_slot)?;
    let block = f.finalized_root;
    let closed = proof.summaries.len() as u64;
    log(format!(
        "summaries {p}: {closed} closed periods, proven at block {block}"
    ));
    let (record, bootstrap) = reader.object(Kind::Bootstrap, p).await?;
    let slot = walked
        .check_bootstrap(&block, &bootstrap)
        .with_context(|| format!("bootstrap:{p}"))?;
    check_fork(spec, &record, slot)?;
    log(format!("bootstrap {p}: block {block} at slot {slot}"));
    walk.summaries_period = Some(p);
    walk.closed_periods = closed;
    walk.bootstrap_slot = Some(slot);
    walk.block_summary_roots = proof.summaries.iter().map(|(b, _)| *b).collect();
    Ok(walk)
}

/// The newest batch-list record, from the clock's interval (of `interval` epochs) back
/// [`POSTAGE_STEP_BACK`] more: its key and list. Only the SOC's owner vouches for it.
async fn batch_list(
    reader: &Reader,
    spec: &ChainSpec,
    now_slot: u64,
    interval: u64,
    log: &mut dyn FnMut(String),
) -> Result<(u64, BatchList)> {
    let now = spec.epoch_of(now_slot) / interval;
    for h in (now.saturating_sub(POSTAGE_STEP_BACK)..=now)
        .rev()
        .map(|i| i * interval)
    {
        // As the app's `batchList()`: one that cannot be read or decoded is passed over.
        match reader
            .object(Kind::Batches, h)
            .await
            .and_then(|(_, data)| BatchList::decode(&data))
        {
            Ok(list) => {
                log(format!(
                    "batches {h}: {} batches listed",
                    list.batches.len()
                ));
                return Ok((h, list));
            }
            Err(err) => log(format!("batches {h}: skipped, {err:#}")),
        }
    }
    bail!(
        "no batch-list record in the {} intervals up to batches:{}: the publisher writes none \
         (no --lc1-postage-list), or is behind",
        POSTAGE_STEP_BACK + 1,
        now * interval
    )
}

/// The newest postage record that verifies, from the clock's interval (of `interval`
/// epochs) back [`POSTAGE_STEP_BACK`] more, each tried on a copy of `walked` (the store after the period
/// walk). One that is missing, attested too early, or wrong is skipped with its reason; a
/// record that verifies but lacks a batch of `strict` fails the check; one that lacks only
/// others (a list read from a batch-list record) is passed over for an older one.
#[allow(clippy::too_many_arguments)]
async fn postage(
    reader: &Reader,
    spec: &ChainSpec,
    walked: &Verifier,
    now_slot: u64,
    interval: u64,
    batches: &[B256],
    strict: &[B256],
    log: &mut dyn FnMut(String),
) -> Result<(u64, Funding)> {
    let mut unproven = None;
    let now = spec.epoch_of(now_slot) / interval;
    for h in (now.saturating_sub(POSTAGE_STEP_BACK)..=now)
        .rev()
        .map(|i| i * interval)
    {
        let found = async {
            let (record, data) = reader.object(Kind::Postage, h).await?;
            let proof = StorageProof::decode(&data)?;
            let mut trial = Verifier::restore(spec, &walked.save())?;
            let (f, proven) = trial.check_postage(h, now_slot, &proof)?;
            check_fork(spec, &record, f.attested_slot)?;
            anyhow::Ok(proven)
        };
        match found.await {
            Ok(proven) => {
                // `strict`: batches whose absence fails the check; the others' absence
                // passes this record over for an older one.
                let lenient = batches.iter().any(|b| !strict.contains(b));
                if lenient && !strict.is_empty() {
                    stamp::funding(&proven, strict).with_context(|| format!("postage:{h}"))?;
                }
                let funding = match stamp::funding(&proven, batches) {
                    Ok(f) => f,
                    Err(err) if lenient => {
                        log(format!("postage {h}: passed over, {err:#}"));
                        unproven.get_or_insert(format!("postage:{h}: {err:#}"));
                        continue;
                    }
                    Err(err) => return Err(err.context(format!("postage:{h}"))),
                };
                log(format!(
                    "postage {h}: block {} ({}), price {}",
                    proven.block_number, proven.block_hash, funding.last_price
                ));
                for b in &funding.batches {
                    let days = if funding.last_price == 0 {
                        f64::INFINITY
                    } else {
                        let blocks =
                            b.remaining / alloy::primitives::U256::from(funding.last_price);
                        blocks.saturating_to::<u64>() as f64 * 5.0 / 86_400.0
                    };
                    log(format!(
                        "  batch {}: depth {}, remaining {} per chunk, {days:.1} days",
                        b.id, b.depth, b.remaining
                    ));
                }
                return Ok((h, funding));
            }
            Err(err) => log(format!("postage {h}: skipped, {err:#}")),
        }
    }
    if let Some(first) = unproven {
        bail!("no postage record within reach proves every listed batch; the newest: {first}");
    }
    bail!(
        "no postage record verifies in the {} intervals up to postage:{}: the publisher is \
         behind, or see the reasons above",
        POSTAGE_STEP_BACK + 1,
        now * interval
    )
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;

    use alloy::signers::local::PrivateKeySigner;
    use axum::extract::{Path, State};
    use axum::http::StatusCode;
    use serde_json::Value;

    use super::*;
    use crate::lc1::publish::Publication;
    use crate::lc1::source::split_updates;
    use crate::swarm::file::{chunk_wire, file_tree};

    fn testdata(name: &str) -> Vec<u8> {
        std::fs::read(format!(
            "{}/testdata/lc1/{name}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap()
    }

    pub(crate) fn mainnet() -> ChainSpec {
        let config: Value = serde_json::from_slice(&testdata("spec-mainnet.json")).unwrap();
        let genesis = serde_json::json!({
            "genesis_time": "1606824023",
            "genesis_validators_root": "0x4b363db94e286120d76eb905340fdd4e54bfe9f06bf33ff6cf5ad27f511bfe95",
        });
        ChainSpec::from_json(&config["data"], &genesis).unwrap()
    }

    pub(crate) type Chunks = Arc<HashMap<String, Vec<u8>>>;

    /// A Bee answering `GET /chunks/{address}` from `chunks`, otherwise as Bee 2.8.3 does
    /// (500 `read chunk failed`).
    pub(crate) async fn serve(chunks: Chunks) -> Bee {
        async fn chunk(
            State(chunks): State<Chunks>,
            Path(address): Path<String>,
        ) -> Result<Vec<u8>, (StatusCode, &'static str)> {
            chunks.get(&address).cloned().ok_or((
                StatusCode::INTERNAL_SERVER_ERROR,
                r#"{"code":500,"message":"read chunk failed"}"#,
            ))
        }
        let app = axum::Router::new()
            .route("/chunks/{address}", axum::routing::get(chunk))
            .with_state(chunks);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Bee::new(url.parse().unwrap()).unwrap().with_retries(1)
    }

    /// Stores `p` as the publisher `signer` would: its files' chunks, then the SOC.
    pub(crate) fn store(
        chunks: &mut HashMap<String, Vec<u8>>,
        signer: &PrivateKeySigner,
        p: Publication,
    ) {
        for (_, data) in &p.files {
            file_tree(data, &mut |address, span, payload| {
                chunks.insert(alloy::hex::encode(address), chunk_wire(span, payload));
                Ok(())
            })
            .unwrap();
        }
        let soc = soc::sign(signer, p.identifier, p.payload).unwrap();
        let address = soc_address(&p.identifier, &signer.address());
        chunks.insert(alloy::hex::encode(address), soc.wire());
    }

    /// A record naming a file larger than its kind allows is refused before any of the
    /// file is read.
    #[tokio::test]
    async fn refuses_an_oversized_object() {
        let signer = PrivateKeySigner::random();
        let record = Record {
            kind: Kind::Update,
            key: 1927,
            fork_version: [6, 0, 0, 0],
            object: Object::File {
                reference: B256::repeat_byte(7),
                length: u32::MAX,
            },
        };
        let id = identifier(1, Kind::Update, 1927);
        let soc = soc::sign(&signer, id, record.encode().unwrap()).unwrap();
        let mut chunks = HashMap::new();
        chunks.insert(
            alloy::hex::encode(soc_address(&id, &signer.address())),
            soc.wire(),
        );
        let reader = Reader {
            bee: serve(Arc::new(chunks)).await,
            owner: signer.address(),
            chain_id: 1,
        };
        let err = reader
            .object(Kind::Update, 1927)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("more than the 65536"), "{err}");
        // A record that is not there is missing, not wrong.
        let err = reader.object(Kind::Update, 1928).await.unwrap_err();
        assert!(err.is::<Missing>(), "{err:#}");
    }

    /// Mainnet, measured: the records a publisher anchored at period 1,925 writes by
    /// period 1,927, served by a fake Bee, walked from the anchor of period 1,925.
    #[tokio::test]
    async fn walks_published_records() {
        let spec = mainnet();
        let signer = PrivateKeySigner::random();
        let updates = split_updates(&testdata("updates-mainnet-1925-1926.bin")).unwrap();
        let summaries = testdata("summaries-mainnet-15788992.bin");
        let proof = SummariesProof::decode(&summaries).unwrap();
        let fin = &proof.finality_update;
        // The attested header's slot: the first field of the header the offset at 0 points to.
        let header_at = u32::from_le_bytes(fin[..4].try_into().unwrap()) as usize;
        let attested = u64::from_le_bytes(fin[header_at..header_at + 8].try_into().unwrap());
        assert_eq!(spec.period_of(attested), 1927);
        let e = spec.epoch_of(attested);

        let mut chunks = HashMap::new();
        let anchor_bootstrap = testdata("bootstrap-mainnet-0x3a714899.ssz");
        let publications = [
            (
                Kind::Bootstrap,
                1925,
                15_769_600,
                anchor_bootstrap.as_slice(),
            ),
            (Kind::Update, 1925, 15_769_667, updates[0].as_slice()),
            (Kind::Update, 1926, 15_777_875, updates[1].as_slice()),
            (Kind::Finality, e, attested, fin.as_slice()),
            // The same update filed one epoch later: attested before that epoch, so stale.
            (Kind::Finality, e + 1, attested, fin.as_slice()),
            (Kind::Summaries, 1927, attested, summaries.as_slice()),
        ];
        for (kind, key, slot, object) in publications {
            store(
                &mut chunks,
                &signer,
                Publication::new(&spec, kind, key, slot, object).unwrap(),
            );
        }
        let without_bootstrap = chunks.clone();
        // The finality record of epoch `e` again, but naming the fork of slot 0.
        let mut wrong_fork = chunks.clone();
        store(
            &mut wrong_fork,
            &signer,
            Publication::new(&spec, Kind::Finality, e, 0, fin).unwrap(),
        );
        let later_bootstrap = testdata("bootstrap-mainnet-0x5e82a5a6.ssz");
        store(
            &mut chunks,
            &signer,
            Publication::new(&spec, Kind::Bootstrap, 1927, 15_788_992, &later_bootstrap).unwrap(),
        );

        let reader = Reader {
            bee: serve(Arc::new(chunks)).await,
            owner: signer.address(),
            chain_id: 1,
        };
        let anchor = (
            1925,
            "0x3a7148994e64106d40403b4639a49f6a8f1da5cec1b26051ec38459c73666839"
                .parse()
                .unwrap(),
        );
        // Three epochs on: the finality record of the last finished epoch is missing, the
        // one before is stale, and the reader steps back to the one of epoch `e`.
        let now = (e + 3) * spec.slots_per_epoch;
        let mut lines = Vec::new();
        let walk = check(&reader, &spec, anchor, now, &mut |l| lines.push(l))
            .await
            .unwrap();
        assert_eq!(walk.updates, 2);
        assert_eq!(walk.finality_epoch, Some(e));
        assert_eq!(walk.summaries_period, Some(1927));
        assert_eq!(walk.closed_periods, 1927 - 758);
        assert_eq!(walk.bootstrap_slot, Some(15_788_992));
        assert_eq!(walk.finalized_slot, 15_788_992);
        // Bootstrap, two updates, the missing and the stale finality records skipped, the
        // one found, the summaries and their bootstrap.
        assert_eq!(lines.len(), 8, "{lines:#?}");
        assert!(lines[3].starts_with(&format!("finality {}: skipped", e + 2)));
        assert!(lines[4].starts_with(&format!("finality {}: skipped", e + 1)));
        assert!(lines[4].contains("before epoch"), "{}", lines[4]);

        // Summaries without their bootstrap: the check fails, though the walk is fine.
        let unpaired = Reader {
            bee: serve(Arc::new(without_bootstrap)).await,
            ..reader.clone()
        };
        let err = check(&unpaired, &spec, anchor, now, &mut |_| {})
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains("bootstrap:1927"), "{err:#}");
        assert!(err.is::<Missing>(), "{err:#}");

        // A record naming another fork than its object's is skipped like a wrong one.
        let misnamed = Reader {
            bee: serve(Arc::new(wrong_fork)).await,
            ..reader.clone()
        };
        let mut lines = Vec::new();
        let err = check(&misnamed, &spec, anchor, now, &mut |l| lines.push(l))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("publisher is behind"), "{err}");
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with(&format!("finality {e}: skipped"))
                    && l.contains("fork version")),
            "{lines:#?}"
        );

        // In period 1,928 without `update:1927`: not due in its first epoch, overdue after.
        let start_1928 = 1928 * spec.slots_per_period();
        let mut lines = Vec::new();
        let err = check(&reader, &spec, anchor, start_1928 + 3, &mut |l| {
            lines.push(l)
        })
        .await
        .unwrap_err()
        .to_string();
        assert!(err.contains("publisher is behind"), "{err}");
        assert!(
            lines[3].starts_with("update 1927: not due yet"),
            "{lines:#?}"
        );
        let err = check(&reader, &spec, anchor, start_1928 + 2 * 32, &mut |_| {})
            .await
            .unwrap_err();
        assert!(
            format!("{err:#}").contains("update:1927 is overdue"),
            "{err:#}"
        );

        // Another owner's records are not this publisher's.
        let other = Reader {
            owner: PrivateKeySigner::random().address(),
            ..reader.clone()
        };
        assert!(
            check(&other, &spec, anchor, now, &mut |_| {})
                .await
                .is_err()
        );
        // Too far on: no finality record in the epochs a reader steps back.
        let late = (e + 2 + FINALITY_STEP_BACK + 1) * spec.slots_per_epoch;
        let err = check(&reader, &spec, anchor, late, &mut |_| {})
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("publisher is behind"), "{err}");
    }
}
