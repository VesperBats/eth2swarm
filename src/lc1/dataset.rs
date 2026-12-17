//! lc1 as a dataset of the explorer follower (`crate::follow`): the light-client records of
//! [docs/lc1.md](../../docs/lc1.md).
//!
//! lc1's records follow the beacon chain's clock, not the execution blocks. On every block
//! the follower hands it, and on every tick while the follower waits for one, it runs its
//! [`Publisher`] for the wall-clock slot, at most once a slot (more often while it backfills
//! period updates), stores the files the due records name, and returns the records to write
//! ahead. The follower polls once a slot, so lc1 keeps publishing while finality stalls. Since the
//! follower saves lc1's state together with those records, a crash either loses both (the
//! next run fetches them again) or keeps both (the follower publishes the saved records).

use std::time::{SystemTime, UNIX_EPOCH};

use alloy::primitives::{Address, B256};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use super::list;
use super::postage::HeadProofs;
use super::publish::{self, Publisher};
use super::record::{Kind, identifier};
use super::source::{BeaconApi, ChainSpec};
use crate::follow::{Block, BoxFuture, Dataset, NotPutBack, OpenDataset, Prepared};
use crate::sink::{Object, Sink};
use crate::swarm::bee::Bee;
use crate::swarm::soc::soc_address;
use ethswarm_verify::lc1::fill::{BatchFill, Fill};
use ethswarm_verify::lc1::postage::POSTAGE_STAMP;

/// What the follower saves for lc1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Saved {
    publisher: publish::State,
    /// The next block lc1 needs: a resumed run starts there.
    next_block: u64,
    /// The block root the store was started from.
    anchor: B256,
    /// Whether summaries records are published (docs/lc1-postage.md): fixed for the
    /// window. States written before the option have them.
    #[serde(default = "yes")]
    summaries: bool,
}

fn yes() -> bool {
    true
}

/// How lc1 runs beyond docs/lc1.md (docs/lc1-postage.md).
#[derive(Debug, Clone, Default)]
pub struct Options {
    /// `--lc1-no-summaries`: no summaries records (a beacon node without Lodestar's
    /// endpoint); bootstrap records still go out.
    pub no_summaries: bool,
    /// `--lc1-postage`: the postage batches whose PostageStamp slots a postage record
    /// proves, from --rpc's head proofs. Empty: no postage records.
    pub postage: Vec<B256>,
    /// `--lc1-postage-list`: a file naming the batches to prove and list, read again while
    /// the publisher runs (docs/lc1-postage.md, *Batch lists*); `postage` batches it does not
    /// name are proven besides, not listed.
    pub postage_list: Option<std::path::PathBuf>,
    /// `--lc1-postage-interval`: epochs between postage records; `None`, an hour.
    pub postage_interval: Option<u64>,
    /// `--lc1-postage-every-epoch`: also a short-lived postage record every epoch, on
    /// rolling batches (docs/lc1-postage.md, *Every epoch*).
    pub postage_every_epoch: bool,
    /// `--lc1-postage-fill`: with each interval's postage record, a fill record of the
    /// same batches from the follower's Bee node (docs/lc1-postage.md, *Fill records*).
    pub postage_fill: bool,
}

pub struct Lc1 {
    publisher: Publisher,
    next_block: u64,
    anchor: B256,
    summaries: bool,
    /// The clock slot of the last step: lc1 steps at most once a slot.
    last_step: Option<u64>,
    /// The last step published period updates and more are due: the next one may come
    /// within the same slot.
    backfilling: bool,
    /// The last call's step published nothing and was held up ([`Publisher::stalled`]);
    /// `None` after a call that did not step.
    stall: Option<String>,
    /// The Bee node fill records are read from (`--lc1-postage-fill`), for the batches
    /// the postage records prove.
    fill: Option<Bee>,
    /// The head proofs' batches, and the list file they follow (`--lc1-postage-list`).
    postage: Option<(HeadProofs, Option<list::Source>)>,
}

impl Lc1 {
    /// Opens lc1 on the follower's beacon node (`--beacon`; Lodestar, for the summaries).
    /// `anchor`, on a first run: the trusted finalized block the light-client store starts
    /// from, whose period is the first one with a published update.
    pub async fn open<P: alloy::providers::Provider + Clone + 'static>(
        o: OpenDataset<'_, P>,
        anchor: Option<B256>,
        options: &Options,
    ) -> Result<Self> {
        let beacon_url = o
            .beacon
            .context("lc1 needs --beacon <beacon node URL> (Lodestar)")?;
        let beacon = beacon_url.to_string();
        let api = || BeaconApi::new(&beacon);
        let spec = api()?.chain_spec().await?;
        ensure!(
            spec.chain_id == o.chain_id,
            "the beacon node {} is on chain {}, the follower on chain {}",
            crate::swarm::bee::shown_url(beacon_url),
            spec.chain_id,
            o.chain_id
        );
        let list = options
            .postage_list
            .clone()
            .map(|path| list::Source::open(path, options.postage.clone()))
            .transpose()?;
        let postage = if options.postage.is_empty() && list.is_none() {
            None
        } else {
            ensure!(
                o.chain_id == 100,
                "--lc1-postage proves PostageStamp on Gnosis Chain (100), the follower is on \
                 chain {}",
                o.chain_id
            );
            Some(
                HeadProofs::start(
                    o.provider.clone(),
                    POSTAGE_STAMP,
                    list.as_ref().map_or_else(
                        || std::sync::Arc::new(list::Snapshot::fixed(options.postage.clone())),
                        list::Source::current,
                    ),
                )
                .await?,
            )
        };
        let interval = options.postage_interval.unwrap_or(spec.postage_interval());
        ensure!(
            interval > 0,
            "--lc1-postage-interval must be at least one epoch"
        );
        let fill = if options.postage_fill {
            let bee = o
                .bee
                .context("--lc1-postage-fill reads the batches' fill from --bee, not --out")?;
            Some(bee.clone())
        } else {
            None
        };
        let held = postage.clone().map(|p| (p, list));
        let configure = |p: Publisher, summaries: bool| {
            let p = if summaries { p } else { p.without_summaries() };
            match postage.clone() {
                Some(proofs) if options.postage_every_epoch => {
                    p.with_postage(proofs, interval).with_fast_postage()
                }
                Some(proofs) => p.with_postage(proofs, interval),
                None => p,
            }
        };
        match o.saved {
            None | Some(serde_json::Value::Null) => {
                let anchor =
                    anchor.context("lc1's first run needs --lc1-anchor <finalized block root>")?;
                let summaries = !options.no_summaries;
                let publisher =
                    configure(Publisher::start(api()?, &spec, anchor).await?, summaries);
                if let Some(bee) = o.bee {
                    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
                    let first = publisher.state().next_update;
                    let due = spec.slot_at(now).map_or(first, |s| publisher.due_period(s));
                    refuse_published(bee, o.chain_id, o.signer.address(), first, due).await?;
                }
                Ok(Lc1 {
                    publisher,
                    next_block: o.from,
                    anchor,
                    summaries,
                    last_step: None,
                    backfilling: false,
                    stall: None,
                    fill,
                    postage: held,
                })
            }
            Some(v) => {
                let saved: Saved =
                    serde_json::from_value(v).context("reading lc1's saved state")?;
                ensure!(
                    anchor.is_none_or(|a| a == saved.anchor),
                    "lc1 was started from block {}; --lc1-anchor names another, and a \
                     started dataset keeps its anchor",
                    saved.anchor
                );
                ensure!(
                    saved.summaries || options.no_summaries,
                    "lc1 was started without summaries records; a resumed run keeps that, so \
                     it needs --lc1-no-summaries again"
                );
                ensure!(
                    !saved.summaries || !options.no_summaries,
                    "lc1 was started with summaries records; --lc1-no-summaries cannot turn \
                     them off in a started window"
                );
                Ok(Lc1 {
                    publisher: configure(
                        Publisher::resume(api()?, &spec, saved.publisher)?,
                        saved.summaries,
                    ),
                    next_block: saved.next_block,
                    anchor: saved.anchor,
                    summaries: saved.summaries,
                    last_step: None,
                    backfilling: false,
                    stall: None,
                    fill,
                    postage: held,
                })
            }
        }
    }

    async fn step(&mut self, sink: &Sink) -> Result<Vec<Prepared>> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        let slot = self
            .publisher
            .spec()
            .slot_at(now)
            .context("the beacon chain has not started")?;
        // Once a slot; a backfill that is moving goes on at the next call (the next block,
        // or the next poll when lc1 runs alone: 16 periods per 12 s). One that is stuck
        // (an update not served, or refused) waits for the next slot like any step.
        self.stall = None;
        if self.last_step.is_some_and(|s| s >= slot) && !self.backfilling {
            return Ok(Vec::new());
        }
        self.last_step = Some(slot);
        // A changed batch list goes to the head proofs: the records of heads proven from now
        // on prove and list it.
        if let Some((proofs, Some(list))) = &mut self.postage
            && let Some(batches) = list.refresh()
        {
            proofs.set_batches(batches);
        }
        let before = self.publisher.state().clone();
        let mut publications = self.publisher.step(slot).await?;
        self.stall = self.publisher.stalled().map(str::to_owned);
        // With an interval's postage record, its fill record, under the same key: written
        // ahead with it, so once, like it. A step has at most one (one finality epoch a
        // step, `Publisher::postage_of`). One that cannot be read now (within `FILL_WAIT`)
        // is skipped, not retried: the next interval's comes an interval later.
        if let Some(bee) = &self.fill
            && let Some(snapshot) = self.publisher.interval_batches()
            && let Some(h) = publications
                .iter()
                .find(|p| p.kind == Kind::Postage && !p.short)
                .map(|p| p.key)
        {
            let batches = &snapshot.proven;
            match fill_publication(self.publisher.spec(), bee, batches, h, slot, FILL_WAIT).await {
                Ok(p) => publications.push(p),
                Err(e) => tracing::warn!("lc1: no fill record for postage:{h}: {e:#}"),
            }
        }
        // Moving: a whole batch went out and more is due (a batch cut short is stuck).
        self.backfilling = self.publisher.state().next_update - before.next_update
            == publish::UPDATES_PER_STEP
            && self.publisher.behind(slot);
        // Records go back only once their files are stored. If that fails, the publisher
        // is put back, so the same records come due again at the next step.
        let short_stored = match store_files(sink, &publications).await {
            Ok(s) => s,
            Err(e) => {
                if let Err(reset) = self.publisher.reset(before) {
                    return Err(anyhow::Error::new(NotPutBack(format!(
                        "lc1 could not be put back ({reset:#}) after: {e:#}"
                    ))));
                }
                self.backfilling = false;
                return Err(e);
            }
        };
        Ok(publications
            .into_iter()
            .filter(|p| short_stored || !p.short)
            .map(prepared)
            .collect())
    }
}

/// How long a step waits for --bee's `/stamps` before it writes no fill record. The whole
/// follower step waits with it (this step's records, and every dataset of the follower),
/// once an interval: two Gnosis slots at most. A node that answers slower loses its fill
/// records, which the log says once an interval.
const FILL_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// The fill record `fill:<h>` for the step at `slot`, from `bee` within `wait`.
async fn fill_publication(
    spec: &ChainSpec,
    bee: &Bee,
    batches: &[B256],
    h: u64,
    slot: u64,
    wait: std::time::Duration,
) -> Result<publish::Publication> {
    let fill = tokio::time::timeout(wait, fill_record(bee, batches))
        .await
        .map_err(|_| anyhow::anyhow!("--bee did not answer within {wait:?}"))??;
    publish::Publication::new(spec, Kind::Fill, h, slot, &fill.encode()?)
}

/// How full each of `batches` is, as `bee` reports it now (docs/lc1-postage.md, *Fill
/// records*). A batch the node does not list, or lists with figures the record cannot
/// hold, is left out and logged. None of them: an error, and no record that says nothing.
async fn fill_record(bee: &Bee, batches: &[B256]) -> Result<Fill> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let stamps = bee
        .stamps()
        .await
        .context("reading the batches' fill (GET /stamps)")?;
    let mut out = Vec::new();
    for id in batches {
        let Some(s) = stamps.iter().find(|s| s.batch_id == *id) else {
            tracing::warn!("lc1: batch {id} is not on the Bee node: not in the fill record");
            continue;
        };
        let entry = BatchFill {
            id: *id,
            depth: s.depth,
            bucket_depth: s.bucket_depth,
            immutable: s.immutable.unwrap_or(false),
            utilization: u32::try_from(s.utilization).unwrap_or(u32::MAX),
        };
        // Checked as a reader will, one batch at a time.
        match (Fill {
            at: now,
            batches: vec![entry],
        })
        .encode()
        {
            Ok(_) => out.push(entry),
            Err(e) => tracing::warn!("lc1: batch {id} left out of the fill record: {e:#}"),
        }
    }
    ensure!(
        !out.is_empty(),
        "the Bee node lists none of the proven batches (--lc1-postage, --lc1-postage-list; is --bee the node that owns them?)"
    );
    Ok(Fill {
        at: now,
        batches: out,
    })
}

/// Stores the files the publications name, all of them before any record is saved.
/// Whether the short-lived ones' files were stored: they are optional (a later epoch writes
/// a newer one), so a failure there drops them, and never holds up the others.
async fn store_files(sink: &Sink, publications: &[publish::Publication]) -> Result<bool> {
    let group = |short: bool| -> Vec<&publish::Publication> {
        publications
            .iter()
            .filter(|p| p.short == short && !p.files.is_empty())
            .collect()
    };
    let lasting = group(false);
    if !lasting.is_empty() {
        store_group(sink, sink.stamp(None).await?, &lasting).await?;
    }
    let short = group(true);
    if short.is_empty() {
        return Ok(true);
    }
    let stored = async { store_group(sink, sink.stamp_short().await?, &short).await }.await;
    if let Err(e) = &stored {
        tracing::warn!("lc1: short-lived records dropped: {e:#}");
    }
    Ok(stored.is_ok())
}

async fn store_group(
    sink: &Sink,
    stamp: crate::sink::Stamp,
    publications: &[&publish::Publication],
) -> Result<()> {
    let mut writer = sink.writer(stamp);
    for p in publications {
        for (reference, data) in &p.files {
            writer
                .put(Object::File {
                    reference: *reference,
                    data: data.clone(),
                })
                .await?;
        }
    }
    writer.finish().await
}

/// lc1's records are write-once: a first run under a key that already publishes lc1 (a
/// lost state directory, a second window) would write a second version of them. Looked
/// for, under this key: `update:<first>` (this run's first update; there whenever a key
/// publishing from an older anchor has gone past it), the two newest due updates and
/// `summaries:` of the anchor's period and of the three newest (a key publishing now, from
/// an anchor in one of them, before its first update is due). A chunk that comes back refuses the run;
/// a miss lets it start (Bee answers a missing chunk with 404 or 500 `read chunk
/// failed`, see [`Bee::get_chunk_if_any`]), any other error fails it.
async fn refuse_published(
    bee: &Bee,
    chain_id: u64,
    owner: Address,
    first: u64,
    due: u64,
) -> Result<()> {
    let mut looked_for = vec![(Kind::Update, first)];
    looked_for.extend(
        (due.saturating_sub(2)..due)
            .filter(|&p| p != first)
            .map(|p| (Kind::Update, p)),
    );
    // Summaries come with the period finality reaches, which lags the clock: an anchor's
    // own, and the newest three.
    // A run without summaries publishes the bootstrap records alone: looked for alike.
    for kind in [Kind::Summaries, Kind::Bootstrap] {
        looked_for.push((kind, first));
        looked_for.extend(
            (due.saturating_sub(2)..=due)
                .filter(|&p| p != first)
                .map(|p| (kind, p)),
        );
    }
    let bee = bee.clone().with_retries(2);
    for (kind, p) in looked_for {
        let label = format!("{}:{p}", kind.label());
        let address = soc_address(&identifier(chain_id, kind, p), &owner);
        let found = bee.get_chunk_if_any(&address).await.with_context(|| {
            format!("looking for an lc1 {label} of owner {owner} before a first run")
        })?;
        ensure!(
            found.is_none(),
            "owner {owner} already publishes lc1 on chain {chain_id} ({label} is there); \
             restore its state directory instead of starting over, or use another key"
        );
    }
    Ok(())
}

fn prepared(p: publish::Publication) -> Prepared {
    Prepared {
        identifier: p.identifier,
        payload: p.payload,
        short: p.short,
    }
}

impl Dataset for Lc1 {
    fn name(&self) -> &'static str {
        "lc1"
    }

    fn resume_from(&self) -> u64 {
        self.next_block
    }

    fn block<'a>(
        &'a mut self,
        block: &'a Block,
        sink: &'a Sink,
    ) -> BoxFuture<'a, Result<Vec<Prepared>>> {
        Box::pin(async move {
            self.next_block = self.next_block.max(block.block.header.number + 1);
            self.step(sink).await
        })
    }

    fn finish<'a>(&'a mut self, _sink: &'a Sink) -> BoxFuture<'a, Result<Vec<Prepared>>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn tick<'a>(&'a mut self, sink: &'a Sink) -> BoxFuture<'a, Result<Vec<Prepared>>> {
        Box::pin(self.step(sink))
    }

    /// lc1 follows the beacon chain's clock: run alone, it needs no execution blocks.
    fn needs_blocks(&self) -> bool {
        false
    }

    fn stalled(&self) -> Option<String> {
        self.stall.clone()
    }

    fn state(&self) -> serde_json::Value {
        serde_json::to_value(Saved {
            publisher: self.publisher.state().clone(),
            next_block: self.next_block,
            anchor: self.anchor,
            summaries: self.summaries,
        })
        .expect("lc1's state serializes")
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;

    use super::*;
    use crate::lc1::read::tests::serve;

    /// The fill record lists the batches asked for that the node has, in the order asked,
    /// with Bee's fullest bucket; one the node lacks, or one whose figures the record cannot
    /// hold, is left out.
    #[tokio::test]
    async fn fill_record_reads_the_node() {
        let list = serde_json::json!({ "stamps": [
            {"batchID": "63".repeat(32), "usable": true, "batchTTL": 86400, "immutableFlag": true,
             "depth": 22, "bucketDepth": 16, "utilization": 49},
            {"batchID": "e0".repeat(32), "usable": true, "batchTTL": 86400, "immutableFlag": false,
             "depth": 20, "bucketDepth": 16, "utilization": 3},
            {"batchID": "bb".repeat(32), "usable": true, "batchTTL": 86400,
             "depth": 20, "bucketDepth": 16, "utilization": 99},
        ]});
        let app = axum::Router::new().route(
            "/stamps",
            axum::routing::get(move || {
                let list = list.clone();
                async move { axum::Json(list) }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let bee = Bee::new(url.parse().unwrap()).unwrap();
        let ids = [
            B256::repeat_byte(0xe0),
            B256::repeat_byte(0x11),
            B256::repeat_byte(0x63),
            B256::repeat_byte(0xbb),
        ];
        let secs = || {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs()
        };
        let before = secs();
        let fill = fill_record(&bee, &ids).await.unwrap();
        assert!((before..=secs()).contains(&fill.at));
        assert_eq!(
            fill.batches,
            vec![
                BatchFill {
                    id: ids[0],
                    depth: 20,
                    bucket_depth: 16,
                    immutable: false,
                    utilization: 3
                },
                BatchFill {
                    id: ids[2],
                    depth: 22,
                    bucket_depth: 16,
                    immutable: true,
                    utilization: 49
                },
            ]
        );
        assert_eq!(Fill::decode(&fill.encode().unwrap()).unwrap(), fill);

        // None of the batches on the node: no record.
        let none = fill_record(&bee, &[B256::repeat_byte(0x11)]).await;
        assert!(none.unwrap_err().to_string().contains("lists none"));

        // The publication: kind, key, identifier and the object inline.
        let spec = crate::lc1::read::tests::mainnet();
        let p = fill_publication(&spec, &bee, &ids, 45 * 7, 9_000_000, FILL_WAIT)
            .await
            .unwrap();
        assert_eq!((p.kind, p.key, p.short), (Kind::Fill, 315, false));
        assert_eq!(p.identifier, identifier(spec.chain_id, Kind::Fill, 315));
        assert!(p.files.is_empty());
        assert_eq!(p.label, "fill:315");
    }

    #[tokio::test]
    async fn fill_publication_gives_up_on_a_silent_node() {
        let app = axum::Router::new().route(
            "/stamps",
            axum::routing::get(|| async {
                tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                "late"
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let bee = Bee::new(url.parse().unwrap()).unwrap();
        let spec = crate::lc1::read::tests::mainnet();
        let wait = std::time::Duration::from_millis(200);
        let e = fill_publication(&spec, &bee, &[B256::repeat_byte(1)], 45, 1, wait)
            .await
            .unwrap_err();
        assert!(e.to_string().contains("did not answer"), "{e:#}");
    }

    /// The chunk of record `kind:p` of `owner`, as any content: its address is what counts.
    fn published(owner: &Address, kind: Kind, p: u64) -> (String, Vec<u8>) {
        let address = soc_address(&identifier(1, kind, p), owner);
        (alloy::hex::encode(address), vec![0; 8])
    }

    /// Bee answers the misses as 2.8.3 does (500 `read chunk failed`): a new key starts, a
    /// key with any of the looked-for records is refused.
    #[tokio::test]
    async fn a_first_run_is_refused_under_a_key_that_publishes() {
        let owner = Address::repeat_byte(7);
        let bee = serve(Arc::new(HashMap::new())).await;
        refuse_published(&bee, 1, owner, 10, 20).await.unwrap();
        refuse_published(&bee, 1, owner, 20, 20).await.unwrap();

        for (first, due, record) in [
            // Published from an older anchor, past this one's.
            (10, 20, (Kind::Update, 10)),
            // Publishing up to now, from an older anchor.
            (15, 20, (Kind::Update, 19)),
            (5, 20, (Kind::Update, 18)),
            // Publishing now, from an anchor in the current period: no update yet.
            (20, 20, (Kind::Summaries, 20)),
            (19, 20, (Kind::Summaries, 20)),
            (19, 20, (Kind::Summaries, 19)),
            // An anchor in period 19 from minutes ago, under an older anchor now.
            (10, 20, (Kind::Summaries, 19)),
        ] {
            let chunks = HashMap::from([published(&owner, record.0, record.1)]);
            let bee = serve(Arc::new(chunks)).await;
            let e = refuse_published(&bee, 1, owner, first, due)
                .await
                .unwrap_err();
            let label = format!("{}:{} is there", record.0.label(), record.1);
            assert!(e.to_string().contains(&label), "{first} {due}: {e:#}");
        }
    }
}
