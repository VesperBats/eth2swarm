//! Rolling batches (docs/rolling-batches.md): small, short-lived immutable postage batches
//! that a job buys by itself, within a budget the owner set, for records that are only
//! needed for a while (the per-epoch postage records of docs/lc1-postage.md; later state1's
//! short slices and the head's records). Each batch is bought before the current one runs
//! low, the job switches to it, and the old one expires with what it holds.
//!
//! This is the one exception to "never buy a batch" (`.claude/agent/postage.md`, rule 3):
//!
//! * every batch is immutable, at most depth [`MAX_DEPTH`] and [`MAX_DAYS`] days;
//! * its budget is the node wallet (owner's decision, 2026-12-09): it buys while the wallet
//!   holds the price, and warns once the wallet holds less than [`WARN_PURCHASES`] more
//!   purchases. Optional caps for the last 24 hours and the calendar month (UTC), and a
//!   floor the wallet keeps, are counted in its ledger, a file in the job's state directory;
//! * it never tops up or dilutes.
//!
//! A purchase that is refused (wallet, caps) is no failure while the current batch can
//! still take records: the job goes on with it and warns. Once it cannot, the job fails and
//! says why.
//!
//! **Resumable.** The ledger records a purchase as `pending` under a label unique to it
//! (`<label> #<n>`) before the node is asked, and as `bought` with its ID after. A run that
//! finds a pending purchase looks its label up among the node's batches: found, it is
//! bought; not found, it counts against the budget as spent (the node may still have sent
//! its transaction) and is not looked for again. So a crash costs at most one batch more,
//! never an unbounded number.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use alloy::primitives::B256;
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::swarm::bee::Bee;

/// The deepest batch the manager buys (`.claude/agent/postage.md`, rule 3).
pub const MAX_DEPTH: u8 = 20;
/// The longest lifetime it buys, in days.
pub const MAX_DAYS: f64 = 14.0;
/// PLUR in one xBZZ.
pub const PLUR_PER_BZZ: u128 = 10_000_000_000_000_000;
/// The wallet warning: fewer purchases than this left in it.
pub const WARN_PURCHASES: u128 = 10;
/// How long a new batch may take to become usable before the purchase counts as failed.
const USABLE_WAIT: Duration = Duration::from_secs(900);
/// Between two looks at a batch, at most: the fill grows by one record at a time.
const LOOK_EVERY: Duration = Duration::from_secs(60);

/// What the owner approved for a job.
#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub depth: u8,
    /// Lifetime at purchase, in days.
    pub days: f64,
    /// The batches' label; each purchase adds ` #<n>`.
    pub label: String,
    /// Optional cap for the last 24 hours, PLUR.
    pub per_day: Option<u128>,
    /// Optional cap for the calendar month (UTC), PLUR.
    pub per_month: Option<u128>,
    /// The node wallet keeps at least this much after a purchase, PLUR (0: none).
    pub floor: u128,
    /// A new batch is bought when the current one lives less than this, in days.
    pub renew_days: f64,
    /// … or when its fullest bucket is this full (0 to 1).
    pub renew_fill: f64,
    /// Seconds per block of the chain the node buys on (5 on Gnosis Chain).
    pub block_secs: u64,
    /// Never two purchases closer than this, in hours: a guard against a job that buys
    /// again and again (settings that do not fit, a node that misreports its batches).
    pub min_gap_hours: f64,
}

impl Settings {
    /// Checks the settings against the rule's bounds.
    pub fn check(&self) -> Result<()> {
        ensure!(
            (17..=MAX_DEPTH).contains(&self.depth),
            "rolling batches: depth {} is not between 17 and {MAX_DEPTH}",
            self.depth
        );
        ensure!(
            self.days > 0.0 && self.days <= MAX_DAYS,
            "rolling batches: a lifetime of {} days is not above 0 and at most {MAX_DAYS}",
            self.days
        );
        ensure!(
            self.renew_days >= 0.0 && self.renew_days < self.days,
            "rolling batches: renewing {} days before the end of a {}-day batch",
            self.renew_days,
            self.days
        );
        ensure!(
            self.renew_fill > 0.0 && self.renew_fill < 1.0,
            "rolling batches: a renewal fill of {} is not between 0 and 1",
            self.renew_fill
        );
        ensure!(
            !self.label.is_empty() && self.label.len() <= 100,
            "rolling batches: the label must name the job (at most 100 bytes)"
        );
        ensure!(
            self.per_day != Some(0) && self.per_month != Some(0),
            "rolling batches: a cap of 0 buys nothing"
        );
        ensure!(self.block_secs > 0, "rolling batches: no block time");
        ensure!(
            self.min_gap_hours >= 0.0 && self.min_gap_hours < self.days * 24.0,
            "rolling batches: {} hours between purchases do not fit a {}-day batch",
            self.min_gap_hours,
            self.days
        );
        Ok(())
    }
}

/// An amount of xBZZ given in decimal (`1`, `0.25`), in PLUR.
pub fn parse_bzz(s: &str) -> Result<u128> {
    let (whole, frac) = s.split_once('.').unwrap_or((s, ""));
    ensure!(
        !whole.is_empty() || !frac.is_empty(),
        "not an amount of xBZZ: {s:?}"
    );
    ensure!(
        whole.bytes().all(|b| b.is_ascii_digit()) && frac.bytes().all(|b| b.is_ascii_digit()),
        "not an amount of xBZZ: {s:?}"
    );
    ensure!(frac.len() <= 16, "{s:?}: xBZZ has 16 decimals");
    let w: u128 = if whole.is_empty() { 0 } else { whole.parse()? };
    let f: u128 = if frac.is_empty() {
        0
    } else {
        frac.parse::<u128>()? * 10u128.pow(16 - frac.len() as u32)
    };
    w.checked_mul(PLUR_PER_BZZ)
        .and_then(|w| w.checked_add(f))
        .context("amount too large")
}

/// PLUR as xBZZ with four decimals, for messages.
pub fn bzz(plur: u128) -> String {
    let w = plur / PLUR_PER_BZZ;
    let f = (plur % PLUR_PER_BZZ) / 1_000_000_000_000;
    format!("{w}.{f:04} xBZZ")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Status {
    /// Asked for; the answer was not recorded.
    Pending,
    Bought,
    /// Pending, and the node held no batch of its label within [`USABLE_WAIT`]: maybe
    /// paid, never usable.
    Unknown,
    /// Bought, and never usable within [`USABLE_WAIT`], or reported mutable: paid, not used.
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Purchase {
    n: u64,
    label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    batch: Option<B256>,
    depth: u8,
    /// PLUR per chunk.
    amount: String,
    /// PLUR in all: amount × 2^depth.
    cost: String,
    /// Unix seconds of the request.
    at: u64,
    status: Status,
}

impl Purchase {
    fn cost(&self) -> u128 {
        self.cost.parse().unwrap_or(u128::MAX)
    }
}

/// The ledger, `rolling-<name>.json` in the job's state directory.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Ledger {
    /// The batch records go to now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    current: Option<B256>,
    purchases: Vec<Purchase>,
}

/// The days since 1970-01-01 of a civil date's month start, from a day count (H. Hinnant's
/// `civil_from_days`): `(year, month)`.
fn year_month(unix: u64) -> (i64, u32) {
    let z = (unix / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m)
}

/// What the purchases spent in the 24 hours before `now` and in `now`'s calendar month.
fn spent(purchases: &[Purchase], now: u64) -> (u128, u128) {
    let month = year_month(now);
    purchases.iter().fold((0u128, 0u128), |(d, m), p| {
        let c = p.cost();
        (
            if now.saturating_sub(p.at) < 86_400 {
                d.saturating_add(c)
            } else {
                d
            },
            if year_month(p.at) == month {
                m.saturating_add(c)
            } else {
                m
            },
        )
    })
}

/// Why a purchase of `cost` would break the settings, if it would.
fn refusal(
    s: &Settings,
    purchases: &[Purchase],
    now: u64,
    cost: u128,
    wallet: u128,
) -> Option<String> {
    let (day, month) = spent(purchases, now);
    if let Some(cap) = s.per_day
        && day.saturating_add(cost) > cap
    {
        return Some(format!(
            "it would spend {} in 24 hours, more than the cap of {} a day ({} spent)",
            bzz(day.saturating_add(cost)),
            bzz(cap),
            bzz(day)
        ));
    }
    if let Some(cap) = s.per_month
        && month.saturating_add(cost) > cap
    {
        return Some(format!(
            "it would spend {} this month, more than the cap of {} ({} spent)",
            bzz(month.saturating_add(cost)),
            bzz(cap),
            bzz(month)
        ));
    }
    if wallet < cost.saturating_add(s.floor) {
        return Some(format!(
            "the node wallet holds {}: after {} it would be below the floor of {}. Fund the \
             node's wallet",
            bzz(wallet),
            bzz(cost),
            bzz(s.floor)
        ));
    }
    None
}

/// What a node says of a bought batch ([`Rolling::look`]).
enum Look {
    Usable,
    NotYet,
    Bad(String),
}

/// Why a purchase at `now` would come too soon after the last one, if it would.
fn too_soon(s: &Settings, ledger: &Ledger, now: u64) -> Option<String> {
    let last = ledger.purchases.iter().map(|p| p.at).max()?;
    let gap = (s.min_gap_hours * 3600.0) as u64;
    (now.saturating_sub(last) < gap).then(|| {
        format!(
            "the last batch was bought {} minutes ago, and none is bought within {} hours of \
             another: check the rolling settings (depth, --rolling-days, renewal) and the node",
            now.saturating_sub(last) / 60,
            s.min_gap_hours
        )
    })
}

/// The newest purchase, if it was bought and never made the current batch.
fn unused(ledger: &Ledger) -> Option<B256> {
    let p = ledger.purchases.last()?;
    (p.status == Status::Bought && p.batch.is_some() && p.batch != ledger.current)
        .then_some(p.batch)
        .flatten()
}

/// Whether batch `info` still takes records under `s`: usable, immutable, living more than
/// the renewal margin, and below the renewal fill.
fn healthy(s: &Settings, info: &crate::swarm::bee::BatchInfo) -> bool {
    let fill = info.utilization as f64 / info.bucket_capacity().max(1) as f64;
    info.exists
        && info.usable
        && info.immutable == Some(true)
        && info.ttl as f64 > s.renew_days * 86_400.0
        && fill < s.renew_fill
}

/// Whether it can still take a record at all, a refused purchase notwithstanding: usable,
/// immutable, an hour left, and two free chunks in its fullest bucket.
fn usable_still(info: &crate::swarm::bee::BatchInfo) -> bool {
    info.exists
        && info.usable
        && info.immutable == Some(true)
        && info.ttl > 3600
        && info.utilization + 2 <= info.bucket_capacity()
}

/// One job's rolling batches.
pub struct Rolling {
    bee: Bee,
    path: PathBuf,
    settings: Settings,
    inner: tokio::sync::Mutex<Inner>,
    /// Every batch of the ledger, for [`Rolling::is_ours`] without waiting on a purchase.
    known: std::sync::Mutex<std::collections::HashSet<B256>>,
}

struct Inner {
    ledger: Ledger,
    /// When the current batch was last found healthy.
    looked: Option<std::time::Instant>,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl Rolling {
    /// The rolling batches of job `name`, with their ledger in `dir`.
    pub fn open(bee: Bee, dir: &Path, name: &str, settings: Settings) -> Result<Self> {
        settings.check()?;
        let path = dir.join(format!("rolling-{name}.json"));
        let ledger = match std::fs::read(&path) {
            Ok(b) => serde_json::from_slice(&b)
                .with_context(|| format!("reading the ledger {}", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ledger::default(),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        let known = ledger.purchases.iter().filter_map(|p| p.batch).collect();
        Ok(Self {
            bee,
            path,
            settings,
            known: std::sync::Mutex::new(known),
            inner: tokio::sync::Mutex::new(Inner {
                ledger,
                looked: None,
            }),
        })
    }

    /// Whether `batch` is one this job bought (a stamp from [`Rolling::batch`]).
    pub fn is_ours(&self, batch: &B256) -> bool {
        self.known.lock().is_ok_and(|k| k.contains(batch))
    }

    /// The ledger's path, which the work item's PR or issue names.
    pub fn ledger_path(&self) -> &Path {
        &self.path
    }

    fn save(&self, ledger: &Ledger) -> Result<()> {
        if let Ok(mut k) = self.known.lock() {
            k.extend(ledger.purchases.iter().filter_map(|p| p.batch));
        }
        crate::addr::io::write_atomic(&self.path, &serde_json::to_vec_pretty(ledger)?)
            .with_context(|| format!("saving the ledger {}", self.path.display()))
    }

    /// The batch to stamp records with now; buys the next one first when the current one
    /// runs low and the budget allows.
    pub async fn batch(&self) -> Result<B256> {
        let mut inner = self.inner.lock().await;
        if let (Some(b), Some(t)) = (inner.ledger.current, inner.looked)
            && t.elapsed() < LOOK_EVERY
        {
            return Ok(b);
        }
        self.settle_pending(&mut inner.ledger).await?;
        // The current batch as the node sees it; one it does not answer for is not usable.
        let current = match inner.ledger.current {
            Some(b) => match self.bee.batch(&b).await {
                Ok(i) => i.map(|i| (b, i)),
                Err(e) => {
                    warn!("rolling batches: the current batch {b}: {e:#}");
                    None
                }
            },
            None => None,
        };
        if let Some((b, info)) = &current
            && healthy(&self.settings, info)
        {
            inner.looked = Some(std::time::Instant::now());
            return Ok(*b);
        }
        // The current one may still take records while the next becomes usable.
        let fallback = current.filter(|(_, info)| usable_still(info));
        let next = match unused(&inner.ledger) {
            Some(n) => Ok(n),
            None => match too_soon(&self.settings, &inner.ledger, now()) {
                Some(why) => Err(anyhow::anyhow!(why)),
                None => self.buy(&mut inner.ledger).await,
            },
        };
        let out = match (next, fallback) {
            // Switched to as soon as the node finds it usable, without holding up the
            // records in the meantime.
            (Ok(n), Some((b, _))) => match self.switch(&mut inner.ledger, n, false).await {
                Ok(Some(x)) => Ok(x),
                Ok(None) => {
                    info!("rolling batches: {n} is not usable yet; stamping with {b} meanwhile");
                    Ok(b)
                }
                Err(e) => {
                    warn!("rolling batches: {e:#}; going on with {b}");
                    Ok(b)
                }
            },
            (Ok(n), None) => match self.switch(&mut inner.ledger, n, true).await {
                Ok(Some(x)) => Ok(x),
                Ok(None) => unreachable!("a switch that waits ends in a batch or an error"),
                Err(e) => Err(e.context(format!(
                    "rolling batches ({}): the current batch cannot take more records",
                    self.settings.label
                ))),
            },
            (Err(e), Some((b, info))) => {
                warn!(
                    "rolling batches ({}): no new batch ({e:#}); going on with {b}, \
                     {:.1} days and {} of {} chunks in its fullest bucket",
                    self.settings.label,
                    info.ttl as f64 / 86_400.0,
                    info.utilization,
                    info.bucket_capacity()
                );
                Ok(b)
            }
            (Err(e), None) => Err(e.context(format!(
                "rolling batches ({}): the current batch cannot take more records and no \
                 new one was bought",
                self.settings.label
            ))),
        };
        if out.is_ok() {
            inner.looked = Some(std::time::Instant::now());
        }
        out
    }

    /// Settles purchases a crash left pending: by their label among the node's batches.
    async fn settle_pending(&self, ledger: &mut Ledger) -> Result<()> {
        if ledger.purchases.iter().all(|p| p.status != Status::Pending) {
            return Ok(());
        }
        let stamps = self.bee.stamps().await?;
        for p in ledger
            .purchases
            .iter_mut()
            .filter(|p| p.status == Status::Pending)
        {
            match stamps.iter().find(|s| s.label == p.label) {
                Some(s) => {
                    p.batch = Some(s.batch_id);
                    p.status = Status::Bought;
                    info!(
                        "rolling batches: purchase {} found: {}",
                        p.label, s.batch_id
                    );
                }
                // A node lists a batch once it has seen its purchase on chain: looked for
                // again until the wait for a new batch is over.
                None if now().saturating_sub(p.at) < USABLE_WAIT.as_secs() => {}
                None => {
                    p.status = Status::Unknown;
                    warn!(
                        "rolling batches: purchase {} was asked for and the node holds no \
                         batch of that label; counted as spent",
                        p.label
                    );
                }
            }
        }
        self.save(ledger)
    }

    /// Buys the next batch within the budget and records it; [`Rolling::switch`] makes it
    /// the current one once it is usable.
    async fn buy(&self, ledger: &mut Ledger) -> Result<B256> {
        let s = &self.settings;
        let chain = self.bee.chain_state().await?;
        let blocks = (s.days * 86_400.0 / s.block_secs as f64).ceil() as u128;
        if let Some(min) = chain.minimum_validity_blocks {
            ensure!(
                blocks > u128::from(min),
                "rolling batches: {} days are {blocks} blocks, not more than the {min} the \
                 contract asks of a new batch",
                s.days
            );
        }
        let amount = chain.current_price.max(1) * blocks;
        let cost = amount << s.depth;
        let wallet = self.bee.wallet_bzz().await?;
        let t = now();
        if let Some(why) = refusal(s, &ledger.purchases, t, cost, wallet) {
            bail!("a new batch of {} is refused: {why}", bzz(cost));
        }
        let n = ledger
            .purchases
            .iter()
            .map(|p| p.n)
            .max()
            .map_or(1, |n| n + 1);
        let label = format!("{} #{n}", s.label);
        ledger.purchases.push(Purchase {
            n,
            label: label.clone(),
            batch: None,
            depth: s.depth,
            amount: amount.to_string(),
            cost: cost.to_string(),
            at: t,
            status: Status::Pending,
        });
        self.save(ledger)?;
        let left = wallet - cost;
        if left < cost.saturating_mul(WARN_PURCHASES) {
            warn!(
                "rolling batches ({}): the node wallet holds {} after this purchase, less \
                 than {WARN_PURCHASES} more batches: fund the node's wallet",
                s.label,
                bzz(left)
            );
        }
        info!(
            "rolling batches: buying {label}: depth {}, {} days, {} ({} left in the wallet \
             after it)",
            s.depth,
            s.days,
            bzz(cost),
            bzz(wallet - cost)
        );
        let id = match self.bee.buy_batch(amount, s.depth, &label).await {
            Ok(id) => id,
            Err(e) => {
                // Left pending: the next call looks for its label.
                return Err(e.context(format!("buying {label}")));
            }
        };
        if let Some(p) = ledger.purchases.iter_mut().find(|p| p.n == n) {
            p.batch = Some(id);
            p.status = Status::Bought;
        }
        self.save(ledger)?;
        Ok(id)
    }

    /// What the node says of bought batch `id` now.
    async fn look(&self, id: B256) -> Look {
        match self.bee.batch(&id).await {
            Ok(Some(info)) if info.usable && info.immutable != Some(true) => {
                Look::Bad(format!("the node bought {id} as a mutable batch"))
            }
            Ok(Some(info)) if info.usable => Look::Usable,
            // Not seen yet (404, or 400 "batch not usable"), or not usable yet.
            _ => Look::NotYet,
        }
    }

    /// Makes bought batch `n` the current one once the node finds it usable: at once, or
    /// with `wait` within [`USABLE_WAIT`] of its purchase (`None`: not yet, without
    /// `wait`). One that is not usable by then, or is mutable, is marked failed, so that a
    /// later purchase can follow it.
    async fn switch(&self, ledger: &mut Ledger, n: B256, wait: bool) -> Result<Option<B256>> {
        let at = ledger
            .purchases
            .iter()
            .find(|p| p.batch == Some(n))
            .map_or(0, |p| p.at);
        loop {
            let why = match self.look(n).await {
                Look::Usable => return self.make_current(ledger, n).map(Some),
                Look::Bad(why) => why,
                Look::NotYet if now().saturating_sub(at) >= USABLE_WAIT.as_secs() => format!(
                    "{n} is not usable {} minutes after its purchase",
                    USABLE_WAIT.as_secs() / 60
                ),
                Look::NotYet if !wait => return Ok(None),
                Look::NotYet => {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    continue;
                }
            };
            if let Some(p) = ledger.purchases.iter_mut().find(|p| p.batch == Some(n)) {
                p.status = Status::Failed;
            }
            self.save(ledger)?;
            bail!("{why}; counted as spent, not used");
        }
    }

    fn make_current(&self, ledger: &mut Ledger, id: B256) -> Result<B256> {
        ledger.current = Some(id);
        self.save(ledger)?;
        let label = ledger
            .purchases
            .iter()
            .find(|p| p.batch == Some(id))
            .map_or("", |p| p.label.as_str());
        info!("rolling batches: now stamping with {id} ({label})");
        Ok(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> Settings {
        Settings {
            depth: 17,
            days: 4.0,
            label: "test".into(),
            per_day: Some(PLUR_PER_BZZ),
            per_month: Some(10 * PLUR_PER_BZZ),
            floor: 5 * PLUR_PER_BZZ,
            renew_days: 1.0,
            renew_fill: 0.8,
            block_secs: 5,
            min_gap_hours: 6.0,
        }
    }

    fn bought(at: u64, cost: u128) -> Purchase {
        Purchase {
            n: 1,
            label: "test #1".into(),
            batch: None,
            depth: 17,
            amount: "1".into(),
            cost: cost.to_string(),
            at,
            status: Status::Bought,
        }
    }

    #[test]
    fn a_bought_batch_not_in_use_is_waited_for_not_bought_again() {
        let id = |b: u8| B256::repeat_byte(b);
        let mut first = bought(1, 1);
        first.batch = Some(id(1));
        let mut ledger = Ledger {
            current: None,
            purchases: vec![first.clone()],
        };
        assert_eq!(unused(&ledger), Some(id(1)));
        ledger.current = Some(id(1));
        assert_eq!(unused(&ledger), None);
        // Still pending, or unknown: settled first, never adopted.
        let mut pending = first.clone();
        pending.batch = None;
        pending.status = Status::Pending;
        ledger.purchases.push(pending.clone());
        assert_eq!(unused(&ledger), None);
        let mut second = first;
        second.batch = Some(id(2));
        ledger.purchases.push(second);
        assert_eq!(unused(&ledger), Some(id(2)));
        // One that never became usable: not waited for again.
        ledger.purchases.last_mut().unwrap().status = Status::Failed;
        assert_eq!(unused(&ledger), None);
    }

    #[test]
    fn never_two_purchases_within_the_gap() {
        let s = settings();
        let mut ledger = Ledger::default();
        assert_eq!(too_soon(&s, &ledger, 100_000), None);
        ledger.purchases.push(bought(100_000, 1));
        assert!(
            too_soon(&s, &ledger, 100_000 + 5 * 3600)
                .unwrap()
                .contains("300 minutes")
        );
        assert_eq!(too_soon(&s, &ledger, 100_000 + 6 * 3600), None);
        assert!(
            Settings {
                min_gap_hours: 96.0,
                ..settings()
            }
            .check()
            .is_err()
        );
    }

    #[test]
    fn amounts_of_xbzz() {
        assert_eq!(parse_bzz("1").unwrap(), PLUR_PER_BZZ);
        assert_eq!(parse_bzz("0.25").unwrap(), PLUR_PER_BZZ / 4);
        assert_eq!(parse_bzz(".5").unwrap(), PLUR_PER_BZZ / 2);
        assert_eq!(
            parse_bzz("10.0000000000000001").unwrap(),
            10 * PLUR_PER_BZZ + 1
        );
        for bad in ["", ".", "1e3", "-1", "1.00000000000000001", "1,5"] {
            assert!(parse_bzz(bad).is_err(), "{bad}");
        }
        assert_eq!(bzz(PLUR_PER_BZZ * 3 / 2), "1.5000 xBZZ");
    }

    #[test]
    fn calendar_months() {
        assert_eq!(year_month(0), (1970, 1));
        // 2026-12-09T10:00Z and 2027-01-01T00:00Z.
        assert_eq!(year_month(1_796_810_400), (2026, 12));
        assert_eq!(year_month(1_798_761_600), (2027, 1));
        assert_eq!(year_month(1_798_761_599), (2026, 12));
        // 2028-02-29.
        assert_eq!(year_month(1_835_395_200), (2028, 2));
    }

    #[test]
    fn the_budget_counts_a_day_back_and_the_calendar_month() {
        let s = settings();
        let now = 1_796_810_400; // 2026-12-09 10:00Z
        let small = PLUR_PER_BZZ / 10;
        let rich = 100 * PLUR_PER_BZZ;
        assert_eq!(refusal(&s, &[], now, small, rich), None);
        // 0.95 spent in the last 24 hours: 0.1 more is over 1 a day.
        let day = vec![bought(now - 3600, PLUR_PER_BZZ * 95 / 100)];
        assert!(
            refusal(&s, &day, now, small, rich)
                .unwrap()
                .contains("a day")
        );
        // 25 hours ago no longer counts for the day.
        let older = vec![bought(now - 25 * 3600, PLUR_PER_BZZ * 95 / 100)];
        assert_eq!(refusal(&s, &older, now, small, rich), None);
        // 9.95 this month (earlier days): over 10.
        let month: Vec<_> = (1..=8)
            .map(|d| bought(now - d * 86_400, PLUR_PER_BZZ * 995 / 800))
            .collect();
        assert!(
            refusal(&s, &month, now, small, rich)
                .unwrap()
                .contains("this month")
        );
        // The same purchases in November do not count in December.
        let november: Vec<_> = (10..=17)
            .map(|d| bought(now - d * 86_400, PLUR_PER_BZZ * 995 / 800))
            .collect();
        assert_eq!(refusal(&s, &november, now, small, rich), None);
        // An unknown purchase counts like a bought one.
        let mut unknown = bought(now - 60, PLUR_PER_BZZ);
        unknown.status = Status::Unknown;
        assert!(refusal(&s, &[unknown], now, small, rich).is_some());
        // The floor: 5.05 in the wallet, 0.1 to spend.
        assert!(
            refusal(&s, &[], now, small, 5 * PLUR_PER_BZZ + PLUR_PER_BZZ / 20)
                .unwrap()
                .contains("floor")
        );
        // The owner's setting: no caps, no floor; the wallet is the budget.
        let wallet_only = Settings {
            per_day: None,
            per_month: None,
            floor: 0,
            ..settings()
        };
        assert_eq!(refusal(&wallet_only, &day, now, small, small), None);
        assert!(refusal(&wallet_only, &[], now, small, small - 1).is_some());
    }

    #[test]
    fn the_settings_keep_the_rules_bounds() {
        assert!(settings().check().is_ok());
        for bad in [
            Settings {
                depth: 21,
                ..settings()
            },
            Settings {
                depth: 16,
                ..settings()
            },
            Settings {
                days: 15.0,
                ..settings()
            },
            Settings {
                renew_days: 4.0,
                ..settings()
            },
            Settings {
                renew_fill: 1.0,
                ..settings()
            },
            Settings {
                per_day: Some(0),
                ..settings()
            },
            Settings {
                label: String::new(),
                ..settings()
            },
        ] {
            assert!(bad.check().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_batch_is_renewed_before_it_runs_low() {
        let s = settings();
        let info = |ttl_days: f64, used: u64| crate::swarm::bee::BatchInfo {
            batch_id: B256::ZERO,
            usable: true,
            ttl: (ttl_days * 86_400.0) as i64,
            immutable: Some(true),
            depth: 17,
            bucket_depth: 16,
            utilization: used,
            label: String::new(),
            exists: true,
        };
        assert!(healthy(&s, &info(3.0, 0)));
        assert!(!healthy(&s, &info(0.9, 0)), "under a day");
        assert!(!healthy(&s, &info(3.0, 2)), "a full bucket of 2");
        assert!(usable_still(&info(0.9, 0)));
        assert!(!usable_still(&info(0.01, 0)));
        assert!(!usable_still(&info(3.0, 1)), "one free chunk is not two");
        let mutable = crate::swarm::bee::BatchInfo {
            immutable: Some(false),
            ..info(3.0, 0)
        };
        assert!(!healthy(&s, &mutable) && !usable_still(&mutable));
    }
}
