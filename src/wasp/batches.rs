//! Wasp's postage batches: bought for free, counted per bucket like Bee's, never on a chain.
//!
//! A simulated chain gives the batches a lifetime: its block number advances every
//! `block_secs` seconds from the store's genesis (kept across restarts), the storage price is
//! fixed, and the chain's total amount is `price · block`. A batch bought with `amount` has the
//! value `total amount at purchase + amount` and expires once the total amount reaches it,
//! which is Bee's model with a constant price. An expired batch disappears from `GET /stamps`
//! and refuses uploads; the chunks it stamped stay readable (Wasp collects no garbage).
//!
//! Every batch has a slot, its position in `state.json`, which the store records with each
//! chunk it stamped. The per-bucket counts are kept in memory and saved on a clean shutdown;
//! after a crash they are counted again from the store's indexes.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use alloy::hex;
use alloy::primitives::{B256, keccak256};
use anyhow::{Context, Result, ensure};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::ApiError;
use super::store::{SHARDS, Store};
use crate::swarm::postage::{BUCKET_DEPTH, MIN_DEPTH};

/// The deepest batch Wasp sells: a bucket's capacity must fit a `u32`.
pub const MAX_DEPTH: u8 = BUCKET_DEPTH + 31;

/// The simulated chain.
#[derive(Debug, Clone)]
pub struct Chain {
    /// Seconds per block.
    pub block_secs: u64,
    /// PLUR per chunk per block.
    pub price: u128,
    /// Blocks a new batch must outlive (Bee's 24 h minimum validity).
    pub minimum_validity_blocks: u64,
    /// Seconds after its purchase before a batch is usable.
    pub usable_after_secs: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    id: B256,
    depth: u8,
    immutable: bool,
    label: String,
    /// PLUR per chunk paid, decimal.
    amount: String,
    /// The chain's total amount at which the batch expires, decimal.
    value: String,
    block: u64,
    created_unix: u64,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct State {
    /// When block 0 of the simulated chain was.
    genesis_unix: u64,
    /// The chain's price and block time, fixed for the store: they price every block since
    /// the genesis, so other values at a restart would rewrite the chain's past.
    price: String,
    block_secs: u64,
    /// The counts files were written at the last shutdown, and nothing was stamped since.
    clean: bool,
    batches: Vec<Record>,
}

struct Batch {
    rec: Record,
    amount: u128,
    value: u128,
    counts: Vec<u32>,
    fullest: u32,
    /// The sum of `counts`.
    stamped: u64,
}

/// What the home page shows of a batch.
#[derive(Debug, Clone)]
pub struct Summary {
    pub id: B256,
    pub label: String,
    pub depth: u8,
    pub immutable: bool,
    pub usable: bool,
    /// Expired: gone from `GET /stamps`, refusing uploads.
    pub expired: bool,
    /// Chunks in the fullest bucket, and what a bucket holds.
    pub fullest: u32,
    pub capacity: u32,
    /// Chunks counted in all buckets (a mutable batch's full buckets count no more).
    pub stamped: u64,
    pub bought_unix: u64,
    /// When it expires, or expired, on the simulated chain.
    pub expires_unix: u64,
}

impl Batch {
    fn capacity(&self) -> u32 {
        1 << (self.rec.depth - BUCKET_DEPTH)
    }

    /// Takes `fullest` and `stamped` from the counts again.
    fn recount(&mut self) {
        self.fullest = self.counts.iter().copied().max().unwrap_or(0);
        self.stamped = self.counts.iter().map(|c| u64::from(*c)).sum();
    }
}

pub struct Batches {
    dir: PathBuf,
    chain: Chain,
    inner: Mutex<Inner>,
}

struct Inner {
    genesis_unix: u64,
    batches: Vec<Batch>,
    /// Purchases so far, for unique batch IDs.
    bought: u64,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Writes `path` through a temporary file and a rename, flushed to disk (rare writes: a
/// purchase, a start, a shutdown); with `dir`, the directory's entry too.
fn write_atomic(path: &Path, data: &[u8], dir: bool) -> Result<()> {
    use std::io::Write;
    let tmp = path.with_extension("tmp");
    let mut f =
        std::fs::File::create(&tmp).with_context(|| format!("creating {}", tmp.display()))?;
    f.write_all(data)
        .and_then(|()| f.sync_all())
        .with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("renaming to {}", path.display()))?;
    if dir {
        sync_dir(path.parent().unwrap_or(Path::new(".")))?;
    }
    Ok(())
}

fn sync_dir(dir: &Path) -> Result<()> {
    let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    std::fs::File::open(dir)
        .and_then(|d| d.sync_all())
        .with_context(|| format!("flushing {}", dir.display()))
}

fn counts_path(dir: &Path, id: &B256) -> PathBuf {
    dir.join("batches")
        .join(format!("{}.counts", hex::encode(id)))
}

fn not_found() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, "batch with id not found")
}

impl Batches {
    /// The batches stored under `dir`. A store that was not shut down cleanly has its counts
    /// taken from `store` again. With `initial` (depth, days), a store without batches gets
    /// one immutable batch of that depth and lifetime.
    pub fn open(
        dir: &Path,
        chain: Chain,
        store: &Store,
        initial: Option<(u8, u64)>,
    ) -> Result<Self> {
        ensure!(chain.block_secs > 0, "block seconds must be positive");
        ensure!(chain.price > 0, "the price must be positive");
        std::fs::create_dir_all(dir.join("batches"))?;
        let path = dir.join("state.json");
        let state: State = match std::fs::read(&path) {
            Ok(b) => {
                serde_json::from_slice(&b).with_context(|| format!("parsing {}", path.display()))?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => State {
                genesis_unix: now(),
                price: chain.price.to_string(),
                block_secs: chain.block_secs,
                clean: true,
                batches: Vec::new(),
            },
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        ensure!(
            state.price == chain.price.to_string() && state.block_secs == chain.block_secs,
            "{} was made with --price {} --block-secs {}, not {} and {}: they price every block \
             since its genesis, so they cannot change for a store (start a new one to change them)",
            dir.display(),
            state.price,
            state.block_secs,
            chain.price,
            chain.block_secs
        );
        let mut batches = Vec::with_capacity(state.batches.len());
        let mut missing = Vec::new();
        for rec in state.batches {
            let amount = rec.amount.parse().context("batch amount")?;
            let value = rec.value.parse().context("batch value")?;
            let counts = match std::fs::read(counts_path(dir, &rec.id)) {
                Ok(b) if state.clean && b.len() == 4 * SHARDS => b
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|c| u32::from_le_bytes(*c))
                    .collect(),
                _ => {
                    // A clean state whose counts file is missing or short is counted again.
                    if state.clean {
                        missing.push(hex::encode(rec.id));
                    }
                    vec![0; SHARDS]
                }
            };
            let mut batch = Batch {
                rec,
                amount,
                value,
                counts,
                fullest: 0,
                stamped: 0,
            };
            batch.recount();
            batches.push(batch);
        }
        if (!state.clean || !missing.is_empty()) && !batches.is_empty() {
            if state.clean {
                tracing::warn!(
                    "counts files missing or short for batches {}: counting stamps from the store",
                    missing.join(", ")
                );
            } else {
                tracing::warn!(
                    "the last run did not shut down cleanly: counting stamps from the store"
                );
            }
            let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
            let counted = store.count_stamps(threads).context("counting stamps")?;
            for (slot, b) in batches.iter_mut().enumerate() {
                b.counts = counted
                    .get(&(slot as u16))
                    .cloned()
                    .unwrap_or(vec![0; SHARDS]);
                // A mutable batch takes chunks beyond a full bucket uncounted.
                let cap = b.capacity();
                b.counts.iter_mut().for_each(|c| *c = (*c).min(cap));
                b.recount();
            }
        }
        let this = Self {
            dir: dir.to_path_buf(),
            chain,
            inner: Mutex::new(Inner {
                genesis_unix: state.genesis_unix,
                bought: batches.len() as u64,
                batches,
            }),
        };
        if let Some((depth, days)) = initial
            && this.inner.lock().unwrap().batches.is_empty()
        {
            // At least the minimum validity, whatever the days.
            let blocks = days
                .saturating_mul(86_400)
                .div_ceil(this.chain.block_secs)
                .max(this.chain.minimum_validity_blocks);
            // Room up to u128::MAX, less headroom (at most half of it) for the blocks that pass
            // before `buy` reads the chain again.
            let room = u128::MAX - this.total_amount(this.block());
            let room = room - this.chain.price.saturating_mul(1 << 20).min(room / 2);
            let amount = this
                .chain
                .price
                .saturating_mul(u128::from(blocks))
                .saturating_add(1)
                .min(room);
            let id = this
                .buy(amount, depth, true, "wasp")
                .map_err(|e| anyhow::anyhow!("buying the initial batch: {}", e.message))?;
            tracing::info!(
                "initial batch {} (depth {depth}, {days} days)",
                hex::encode(id)
            );
        }
        // Stamps counted from now on are only in memory until the next clean shutdown.
        this.save(false)?;
        Ok(this)
    }

    /// The simulated chain's current block.
    pub fn block(&self) -> u64 {
        let genesis = self.inner.lock().unwrap().genesis_unix;
        now().saturating_sub(genesis) / self.chain.block_secs
    }

    fn total_amount(&self, block: u64) -> u128 {
        self.chain.price.saturating_mul(u128::from(block))
    }

    /// What `GET /chainstate` reports.
    pub fn chain_state(&self) -> Value {
        let block = self.block();
        json!({
            "chainTip": block,
            "block": block,
            "totalAmount": self.total_amount(block).to_string(),
            "currentPrice": self.chain.price.to_string(),
            "minimumValidityBlocks": self.chain.minimum_validity_blocks,
        })
    }

    fn ttl(&self, b: &Batch, block: u64) -> i64 {
        let left = b.value.saturating_sub(self.total_amount(block)) / self.chain.price;
        i64::try_from(left.saturating_mul(u128::from(self.chain.block_secs))).unwrap_or(i64::MAX)
    }

    fn alive(&self, b: &Batch, block: u64) -> bool {
        b.value > self.total_amount(block)
    }

    fn usable(&self, b: &Batch) -> bool {
        now() >= b.rec.created_unix + self.chain.usable_after_secs
    }

    fn describe(&self, b: &Batch, block: u64) -> Value {
        json!({
            "batchID": hex::encode(b.rec.id),
            "utilization": b.fullest,
            "utilizationRatio": f64::from(b.fullest) / f64::from(b.capacity()),
            "usable": self.usable(b),
            "label": b.rec.label,
            "depth": b.rec.depth,
            "amount": b.amount.to_string(),
            "bucketDepth": BUCKET_DEPTH,
            "blockNumber": b.rec.block,
            "immutableFlag": b.rec.immutable,
            "exists": true,
            "batchTTL": self.ttl(b, block),
        })
    }

    /// `GET /stamps`: the batches that have not expired.
    pub fn list(&self) -> Value {
        let block = self.block();
        let inner = self.inner.lock().unwrap();
        let stamps: Vec<Value> = inner
            .batches
            .iter()
            .filter(|b| self.alive(b, block))
            .map(|b| self.describe(b, block))
            .collect();
        json!({ "stamps": stamps })
    }

    /// Every batch, the expired ones too, in the order they were bought.
    pub fn summaries(&self) -> Vec<Summary> {
        let block = self.block();
        let inner = self.inner.lock().unwrap();
        inner
            .batches
            .iter()
            .map(|b| Summary {
                id: b.rec.id,
                label: b.rec.label.clone(),
                depth: b.rec.depth,
                immutable: b.rec.immutable,
                usable: self.usable(b),
                expired: !self.alive(b, block),
                fullest: b.fullest,
                capacity: b.capacity(),
                stamped: b.stamped,
                bought_unix: b.rec.created_unix,
                // The first block whose total amount reaches the value.
                expires_unix: u64::try_from(b.value.div_ceil(self.chain.price))
                    .unwrap_or(u64::MAX)
                    .saturating_mul(self.chain.block_secs)
                    .saturating_add(inner.genesis_unix),
            })
            .collect()
    }

    /// `GET /stamps/{id}`.
    pub fn get(&self, id: &B256) -> Result<Value, ApiError> {
        let block = self.block();
        let inner = self.inner.lock().unwrap();
        inner
            .batches
            .iter()
            .find(|b| b.rec.id == *id && self.alive(b, block))
            .map(|b| self.describe(b, block))
            .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "issuer does not exist"))
    }

    /// `GET /stamps/{id}/buckets`. Only the counts are copied under the lock (256 KiB); the
    /// answer is built after it is let go, so that uploads do not wait for it.
    pub fn buckets(&self, id: &B256) -> Result<Value, ApiError> {
        let block = self.block();
        let (depth, capacity, counts) = {
            let inner = self.inner.lock().unwrap();
            let b = inner
                .batches
                .iter()
                .find(|b| b.rec.id == *id && self.alive(b, block))
                .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "issuer does not exist"))?;
            (b.rec.depth, b.capacity(), b.counts.clone())
        };
        let buckets: Vec<Value> = counts
            .iter()
            .enumerate()
            .map(|(i, c)| json!({"bucketID": i, "collisions": c}))
            .collect();
        Ok(json!({
            "depth": depth,
            "bucketDepth": BUCKET_DEPTH,
            "bucketUpperBound": capacity,
            "buckets": buckets,
        }))
    }

    /// The slot of the batch an upload names, as Bee checks it before taking the body.
    pub fn for_upload(&self, id: &B256) -> Result<u16, ApiError> {
        let block = self.block();
        let inner = self.inner.lock().unwrap();
        let (slot, b) = inner
            .batches
            .iter()
            .enumerate()
            .find(|(_, b)| b.rec.id == *id && self.alive(b, block))
            .ok_or_else(not_found)?;
        if !self.usable(b) {
            return Err(ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "batch not usable yet or does not exist",
            ));
        }
        Ok(slot as u16)
    }

    /// Counts one more chunk in `bucket` of the batch in `slot` (`true`). An immutable batch
    /// refuses a chunk for a full bucket; a mutable one takes it uncounted (`false`), as Bee
    /// takes it by overwriting the bucket's oldest chunk (which Wasp keeps).
    pub fn stamp(&self, slot: u16, bucket: usize) -> Result<bool, ApiError> {
        let mut inner = self.inner.lock().unwrap();
        let b = &mut inner.batches[slot as usize];
        if b.counts[bucket] >= b.capacity() {
            if b.rec.immutable {
                return Err(ApiError::new(
                    StatusCode::PAYMENT_REQUIRED,
                    "batch is overissued",
                ));
            }
            return Ok(false);
        }
        b.counts[bucket] += 1;
        b.fullest = b.fullest.max(b.counts[bucket]);
        b.stamped += 1;
        Ok(true)
    }

    /// Takes back a counted [`Batches::stamp`] whose chunk could not be written.
    pub fn unstamp(&self, slot: u16, bucket: usize) {
        let mut inner = self.inner.lock().unwrap();
        let b = &mut inner.batches[slot as usize];
        b.counts[bucket] = b.counts[bucket].saturating_sub(1);
        b.recount();
    }

    /// `POST /stamps/{amount}/{depth}`: a new batch, usable after the configured delay.
    pub fn buy(
        &self,
        amount: u128,
        depth: u8,
        immutable: bool,
        label: &str,
    ) -> Result<B256, ApiError> {
        if !(MIN_DEPTH..=MAX_DEPTH).contains(&depth) {
            return Err(ApiError::new(StatusCode::BAD_REQUEST, "invalid depth"));
        }
        let minimum = self
            .chain
            .price
            .saturating_mul(u128::from(self.chain.minimum_validity_blocks));
        if amount <= minimum {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "insufficient amount for 24h minimum validity",
            ));
        }
        let block = self.block();
        let value = self
            .total_amount(block)
            .checked_add(amount)
            .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "invalid path params"))?;
        let mut inner = self.inner.lock().unwrap();
        if inner.batches.len() > usize::from(u16::MAX) {
            return Err(ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "wasp: too many batches",
            ));
        }
        let created = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let id = keccak256(
            [
                &b"wasp batch"[..],
                &created.as_nanos().to_le_bytes(),
                &inner.bought.to_le_bytes(),
                self.dir.as_os_str().as_encoded_bytes(),
            ]
            .concat(),
        );
        inner.bought += 1;
        inner.batches.push(Batch {
            rec: Record {
                id,
                depth,
                immutable,
                label: label.to_string(),
                amount: amount.to_string(),
                value: value.to_string(),
                block,
                created_unix: created.as_secs(),
            },
            amount,
            value,
            counts: vec![0; SHARDS],
            fullest: 0,
            stamped: 0,
        });
        // Written under the lock: two purchases never write the file at once, nor an older
        // list over a newer one. Uploads wait meanwhile (`stamp` takes this lock); purchases
        // are rare.
        if let Err(e) = write_atomic(
            &self.dir.join("state.json"),
            &self.state(&inner, false),
            true,
        ) {
            inner.batches.pop();
            return Err(ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("{e:#}"),
            ));
        }
        Ok(id)
    }

    /// `PATCH /stamps/dilute/{id}/{depth}`: a deeper batch with the same remaining value, as
    /// the postage contract's `increaseDepth`: every bucket holds `2^(depth - old depth)` times
    /// the chunks, and the value left is spread over them, so the TTL divides by that factor.
    /// The counts and the amount paid stay. Refused: a mutable batch (unlike Bee), one not
    /// usable yet, a depth not deeper or deeper than Wasp sells, and a dilution that would
    /// leave less than the minimum validity, as a purchase is.
    pub fn dilute(&self, id: &B256, depth: u8) -> Result<(), ApiError> {
        let block = self.block();
        let total = self.total_amount(block);
        let mut inner = self.inner.lock().unwrap();
        let slot = inner
            .batches
            .iter()
            .position(|b| b.rec.id == *id && self.alive(b, block))
            .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "issuer does not exist"))?;
        let b = &inner.batches[slot];
        // A mutable batch's counts stop at the capacity while it takes more chunks, so a
        // deeper one would count differently after a restart; the project refuses mutable
        // batches anyway (.claude/agent/postage.md).
        if !b.rec.immutable {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "wasp: only an immutable batch is diluted",
            ));
        }
        if !self.usable(b) {
            return Err(ApiError::new(StatusCode::BAD_REQUEST, "batch not usable"));
        }
        if depth <= b.rec.depth || depth > MAX_DEPTH {
            return Err(ApiError::new(StatusCode::BAD_REQUEST, "invalid depth"));
        }
        let shift = u32::from(depth - b.rec.depth);
        let left = (b.value - total) >> shift;
        // As a purchase: what is left must outlive the minimum validity, or the dilution
        // would expire the batch it answers for.
        if left
            <= self
                .chain
                .price
                .saturating_mul(u128::from(self.chain.minimum_validity_blocks))
        {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "insufficient amount for 24h minimum validity",
            ));
        }
        let value = total + left;
        let old = (b.rec.clone(), b.value);
        let b = &mut inner.batches[slot];
        // The amount paid stays; the depth and the value it expires at change.
        b.rec.depth = depth;
        b.rec.value = value.to_string();
        b.value = value;
        // Written under the lock, like a purchase; put back if it cannot be written.
        if let Err(e) = write_atomic(
            &self.dir.join("state.json"),
            &self.state(&inner, false),
            true,
        ) {
            let b = &mut inner.batches[slot];
            (b.rec, b.value) = old;
            return Err(ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("{e:#}"),
            ));
        }
        Ok(())
    }

    fn state(&self, inner: &Inner, clean: bool) -> Vec<u8> {
        serde_json::to_vec_pretty(&State {
            genesis_unix: inner.genesis_unix,
            price: self.chain.price.to_string(),
            block_secs: self.chain.block_secs,
            clean,
            batches: inner.batches.iter().map(|b| b.rec.clone()).collect(),
        })
        .expect("serializable")
    }

    /// Writes the batches; with `clean`, their counts too, which a restart then takes as they
    /// are (call it last, when nothing is stamped any more).
    pub fn save(&self, clean: bool) -> Result<()> {
        let inner = self.inner.lock().unwrap();
        if clean {
            for b in &inner.batches {
                let bytes: Vec<u8> = b.counts.iter().flat_map(|c| c.to_le_bytes()).collect();
                write_atomic(&counts_path(&self.dir, &b.rec.id), &bytes, false)?;
            }
            sync_dir(&self.dir.join("batches"))?;
        }
        write_atomic(
            &self.dir.join("state.json"),
            &self.state(&inner, clean),
            true,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wasp::store::tests::tempdir;

    fn chain() -> Chain {
        Chain {
            block_secs: 1,
            price: 24_000,
            minimum_validity_blocks: 17_280,
            usable_after_secs: 0,
        }
    }

    #[test]
    fn buy_count_refuse_and_survive_a_crash() {
        let dir = tempdir();
        let store = Store::open(&dir, false).unwrap();
        let batches = Batches::open(&dir, chain(), &store, None).unwrap();
        assert_eq!(batches.list()["stamps"].as_array().unwrap().len(), 0);
        assert_eq!(
            batches
                .buy(24_000 * 17_280, 17, true, "x")
                .unwrap_err()
                .status,
            StatusCode::BAD_REQUEST
        );
        let id = batches.buy(420_000_000, 17, true, "e2e").unwrap();
        let info = batches.get(&id).unwrap();
        let ttl = info["batchTTL"].as_i64().unwrap();
        assert!((17_400..=17_500).contains(&ttl), "{ttl}");
        assert_eq!(info["immutableFlag"], true);
        let slot = batches.for_upload(&id).unwrap();
        // Depth 17: two chunks per bucket.
        let a = |last: u8| {
            let mut a = B256::ZERO;
            a.0[31] = last;
            a
        };
        for i in 0..2 {
            store
                .put(
                    &a(i),
                    slot,
                    b"c",
                    || batches.stamp(slot, 0),
                    || batches.unstamp(slot, 0),
                )
                .unwrap();
        }
        let e = store
            .put(
                &a(2),
                slot,
                b"c",
                || batches.stamp(slot, 0),
                || batches.unstamp(slot, 0),
            )
            .unwrap_err();
        assert_eq!(e.status, StatusCode::PAYMENT_REQUIRED);
        // The same chunk again does not count.
        store
            .put(
                &a(1),
                slot,
                b"c",
                || batches.stamp(slot, 0),
                || batches.unstamp(slot, 0),
            )
            .unwrap();
        assert_eq!(batches.get(&id).unwrap()["utilization"], 2);
        assert_eq!(batches.buckets(&id).unwrap()["buckets"][0]["collisions"], 2);
        let summary = |batches: &Batches| {
            let [s] = &batches.summaries()[..] else {
                panic!("one batch")
            };
            (s.fullest, s.capacity, s.stamped, s.usable, s.expired)
        };
        assert_eq!(summary(&batches), (2, 2, 2, true, false));
        // A crash (no clean save): the counts come back from the store.
        drop(batches);
        let batches = Batches::open(&dir, chain(), &store, None).unwrap();
        assert_eq!(batches.get(&id).unwrap()["utilization"], 2);
        assert_eq!(summary(&batches), (2, 2, 2, true, false));
        // A clean shutdown keeps them as saved.
        batches.save(true).unwrap();
        drop(batches);
        let batches = Batches::open(&dir, chain(), &store, Some((20, 1))).unwrap();
        assert_eq!(batches.get(&id).unwrap()["utilization"], 2);
        assert_eq!(summary(&batches), (2, 2, 2, true, false));
        // A clean state whose counts file is gone is counted again.
        batches.save(true).unwrap();
        drop(batches);
        std::fs::remove_file(counts_path(&dir, &id)).unwrap();
        let batches = Batches::open(&dir, chain(), &store, None).unwrap();
        assert_eq!(batches.get(&id).unwrap()["utilization"], 2);
        let e = Batches::open(
            &dir,
            Chain {
                price: 48_000,
                ..chain()
            },
            &store,
            None,
        )
        .err()
        .unwrap();
        assert!(format!("{e:#}").contains("--price 24000"), "{e:#}");
        assert_eq!(
            batches.list()["stamps"].as_array().unwrap().len(),
            1,
            "no initial batch for a store that has one"
        );
        assert_eq!(
            batches.get(&B256::ZERO).unwrap_err().status,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            batches.for_upload(&B256::ZERO).unwrap_err().status,
            StatusCode::NOT_FOUND
        );
    }

    #[test]
    fn odd_amounts_and_settings() {
        let dir = tempdir();
        let store = Store::open(&dir, false).unwrap();
        // Blocks of 11.6 days (the chain stays at block 0 during the test) and one day: the
        // initial batch still gets the minimum validity.
        let batches = Batches::open(
            &dir,
            Chain {
                block_secs: 1_000_000,
                ..chain()
            },
            &store,
            Some((17, 1)),
        )
        .unwrap();
        assert_eq!(batches.list()["stamps"].as_array().unwrap().len(), 1);
        // The largest amount neither panics nor wraps (block 0: nothing to add to it yet).
        let max = batches.buy(u128::MAX, 17, true, "").unwrap();
        assert_eq!(batches.get(&max).unwrap()["batchTTL"], i64::MAX);
        assert_eq!(
            batches.buy(1 << 40, 16, true, "").unwrap_err().status,
            StatusCode::BAD_REQUEST
        );
        // A full mutable bucket takes chunks uncounted, also when counted again after a crash.
        let id = batches.buy(1 << 40, 17, false, "m").unwrap();
        let slot = batches.for_upload(&id).unwrap();
        for i in 0..3u8 {
            let mut a = B256::ZERO;
            a.0[31] = i;
            store
                .put(
                    &a,
                    slot,
                    b"m",
                    || batches.stamp(slot, 0),
                    || batches.unstamp(slot, 0),
                )
                .unwrap();
        }
        assert_eq!(batches.get(&id).unwrap()["utilization"], 2);
        drop(batches);
        let slow = Chain {
            block_secs: 1_000_000,
            ..chain()
        };
        let batches = Batches::open(&dir, slow, &store, None).unwrap();
        assert_eq!(batches.get(&id).unwrap()["utilization"], 2);
        batches.unstamp(slot, 0);
        assert_eq!(batches.get(&id).unwrap()["utilization"], 1);
        let all = batches.summaries();
        let s = all.iter().find(|s| s.id == id).unwrap();
        assert_eq!((s.fullest, s.stamped, s.immutable), (1, 1, false));
        let s = all.iter().find(|s| s.id == max).unwrap();
        assert_eq!((s.expires_unix, s.expired), (u64::MAX, false));
    }

    #[test]
    fn a_new_batch_waits_until_usable() {
        let dir = tempdir();
        let store = Store::open(&dir, false).unwrap();
        let batches = Batches::open(
            &dir,
            Chain {
                usable_after_secs: 3600,
                ..chain()
            },
            &store,
            Some((20, 1)),
        )
        .unwrap();
        let list = batches.list();
        let b = &list["stamps"][0];
        assert_eq!(b["usable"], false);
        assert_eq!(b["depth"], 20);
        let id: B256 = b["batchID"].as_str().unwrap().parse().unwrap();
        assert_eq!(
            batches.for_upload(&id).unwrap_err().status,
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }
}
