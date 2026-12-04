//! Reading lc1 records back from Swarm, and `lc1-check`: the walk a reader makes
//! ([docs/lc1.md](../../docs/lc1.md), *What a reader does with it*).

use alloy::primitives::{Address, B256};
use anyhow::{Context, Result, bail, ensure};

use super::record::{Kind, Object, Record, SummariesProof, identifier};
use super::source::ChainSpec;
use super::verify::Verifier;
use crate::swarm::bee::Bee;
use crate::swarm::file::read_leaves;
use crate::swarm::soc::{self, soc_address};

/// How many epochs a reader steps back from the clock for a finality record.
pub const FINALITY_STEP_BACK: u64 = 8;

/// Reads one publisher's lc1 records on one chain, checking signatures and identities.
#[derive(Clone)]
pub struct Reader {
    pub bee: Bee,
    pub owner: Address,
    pub chain_id: u64,
}

impl Reader {
    /// The record `kind`:`key`, its object fetched and checked against its reference and
    /// length.
    pub async fn object(&self, kind: Kind, key: u64) -> Result<(Record, Vec<u8>)> {
        let id = identifier(self.chain_id, kind, key);
        let address = soc_address(&id, &self.owner);
        let raw = self
            .bee
            .get_chunk(&address)
            .await
            .with_context(|| format!("reading lc1 {}:{key}", kind.label()))?;
        let payload = soc::verify(&raw, &address, &self.owner)?;
        let record = Record::decode_expected(&payload, kind, key)?;
        let data = match &record.object {
            Object::Inline(data) => data.clone(),
            Object::File { reference, length } => {
                // The length is the publisher's word until the file is read: no allocation
                // on it beyond what an lc1 object needs.
                let mut data = Vec::with_capacity((*length as usize).min(1 << 20));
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
}

/// Walks from the anchor `(period, root)` to the newest finality record before the clock
/// slot `now_slot`, then checks the newest summaries and bootstrap records.
pub async fn check(
    reader: &Reader,
    spec: &ChainSpec,
    anchor: (u64, B256),
    now_slot: u64,
    log: &mut dyn FnMut(String),
) -> Result<Walk> {
    let (a, root) = anchor;
    let (_, bootstrap) = reader.object(Kind::Bootstrap, a).await?;
    let mut v = Verifier::from_bootstrap(spec, &root, &bootstrap)?;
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
    let mut walk = Walk::default();
    for p in a..now_period {
        match reader.object(Kind::Update, p).await {
            Ok((_, update)) => {
                let slot = v.apply_update(p, &update)?;
                walk.updates += 1;
                log(format!("update {p}: attested slot {slot}"));
            }
            // The last closed period's update is written one epoch after it closed.
            Err(e) if p + 1 == now_period => {
                log(format!("update {p}: not there yet ({e:#})"));
                break;
            }
            Err(e) => return Err(e),
        }
    }

    // The summaries are checked on the store as the period walk left it: the newest
    // finality record may rotate it to a committee that no longer verifies the records of
    // the period before.
    let mut walked = Verifier::restore(spec, &v.save())?;

    let now_epoch = spec.epoch_of(now_slot);
    // The newest finality record that verifies. One that is missing, or signed by a
    // committee the store does not hold yet (the last update not published), is skipped
    // with its reason.
    for e in (now_epoch.saturating_sub(FINALITY_STEP_BACK)..now_epoch).rev() {
        let found = async {
            let (_, update) = reader.object(Kind::Finality, e).await?;
            v.apply_finality_of(e, &update)
        };
        match found.await {
            Ok(f) => {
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

    // A Gloas state's summaries record is not specified yet: a publisher writes none.
    let (h, _) = v.finalized().context("the store has no finalized header")?;
    if spec.is_gloas(h.slot) {
        log("summaries: none for a Gloas state yet".to_string());
    } else {
        for p in [now_period, now_period.saturating_sub(1)] {
            // A record and its bootstrap are checked as a pair: either failing steps back
            // to the period before.
            let before = walked.save();
            let found = async {
                let (_, data) = reader.object(Kind::Summaries, p).await?;
                let proof = SummariesProof::decode(&data)?;
                // Atomic: a record that fails leaves `walked` as it was for the next one.
                let block = walked.check_summaries(p, &proof)?;
                let (_, bootstrap) = reader.object(Kind::Bootstrap, p).await?;
                let slot = walked
                    .check_bootstrap(&block, &bootstrap)
                    .context("its bootstrap")?;
                anyhow::Ok((proof.summaries.len() as u64, block, slot))
            };
            let (closed, block, slot) = match found.await {
                Ok(found) => found,
                Err(err) => {
                    // Its summaries may have verified and moved the store: back to before.
                    walked = Verifier::restore(spec, &before)?;
                    log(format!("summaries {p}: skipped, {err:#}"));
                    continue;
                }
            };
            walk.summaries_period = Some(p);
            walk.closed_periods = closed;
            walk.bootstrap_slot = Some(slot);
            log(format!(
                "summaries {p}: {closed} closed periods, proven at block {block}"
            ));
            log(format!("bootstrap {p}: block {block} at slot {slot}"));
            break;
        }
        if walk.summaries_period.is_none() {
            bail!("no summaries record verifies for period {now_period} or the one before");
        }
    }

    let (h, r) = v.finalized().context("the store has no finalized header")?;
    walk.finalized_slot = h.slot;
    walk.finalized_root = r;
    Ok(walk)
}

#[cfg(test)]
mod tests {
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

    fn mainnet() -> ChainSpec {
        let config: Value = serde_json::from_slice(&testdata("spec-mainnet.json")).unwrap();
        let genesis = serde_json::json!({
            "genesis_time": "1606824023",
            "genesis_validators_root": "0x4b363db94e286120d76eb905340fdd4e54bfe9f06bf33ff6cf5ad27f511bfe95",
        });
        ChainSpec::from_json(&config["data"], &genesis).unwrap()
    }

    type Chunks = Arc<HashMap<String, Vec<u8>>>;

    /// A Bee answering `GET /chunks/{address}` from `chunks`, 404 otherwise.
    async fn serve(chunks: Chunks) -> Bee {
        async fn chunk(
            State(chunks): State<Chunks>,
            Path(address): Path<String>,
        ) -> Result<Vec<u8>, StatusCode> {
            chunks.get(&address).cloned().ok_or(StatusCode::NOT_FOUND)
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
    fn store(chunks: &mut HashMap<String, Vec<u8>>, signer: &PrivateKeySigner, p: Publication) {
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
        // The signature slot ends the fixed part, where the attested header's offset points.
        let header_at = u32::from_le_bytes(fin[..4].try_into().unwrap()) as usize;
        let sig_slot = u64::from_le_bytes(fin[header_at - 8..header_at].try_into().unwrap());
        assert_eq!(spec.period_of(sig_slot), 1927);
        let e = spec.epoch_of(sig_slot);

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
            (Kind::Finality, e, sig_slot, fin.as_slice()),
            // The same update filed one epoch later: signed before that epoch, so stale.
            (Kind::Finality, e + 1, sig_slot, fin.as_slice()),
            (Kind::Summaries, 1927, 15_788_992, summaries.as_slice()),
        ];
        for (kind, key, slot, object) in publications {
            store(
                &mut chunks,
                &signer,
                Publication::new(&spec, kind, key, slot, object).unwrap(),
            );
        }
        let without_bootstrap = chunks.clone();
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

        // Summaries without their bootstrap: the pair is skipped, and with no summaries of
        // the period before there is nothing to fall back on.
        let unpaired = Reader {
            bee: serve(Arc::new(without_bootstrap)).await,
            ..reader.clone()
        };
        let mut lines = Vec::new();
        let err = check(&unpaired, &spec, anchor, now, &mut |l| lines.push(l))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("no summaries record verifies"), "{err}");
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("summaries 1927: skipped")),
            "{lines:#?}"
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
