//! Rolling batches (docs/rolling-batches.md): small, short-lived immutable postage batches
//! that a job buys by itself, within a budget the owner set, for records that are only
//! needed for a while (the per-epoch postage records of docs/lc1-postage.md; later state1's
//! short slices and the head's records). Each batch is bought before the current one runs
//! low, the job switches to it, and the old one expires with what it holds.
//!
//! This is the one exception to "never buy a batch" (`.claude/agent/postage.md`, rule 3):
//!
//! * every batch is immutable, at most depth [`DEEPEST`] and [`MAX_DAYS`] days;
//! * its budget is the node wallet (owner's decision, 2026-12-09): it buys while the wallet
//!   holds the price, and warns once the wallet holds less than [`WARN_PURCHASES`] more
//!   purchases. Optional caps for the last 24 hours and the calendar month (UTC), and a
//!   floor the wallet keeps, are counted in its ledger, a file in the job's state directory;
//! * it never tops up or dilutes.
//!
//! **Never waits.** The purchase runs in a task of its own, and a new batch is switched to
//! by a later call once the node finds it usable. A purchase that is refused (wallet, caps,
//! the gap) is no failure while the current batch can still take records: the job goes on
//! with it and warns. When no batch can take records, [`Rolling::batch`] returns an error
//! and the caller drops that record (docs/rolling-batches.md); the follower goes on.
//!
//! **The node could not be asked** says nothing of a batch: it is never a reason to buy, nor
//! to give a bought batch up.
//!
//! **Resumable.** The ledger records a purchase as `pending` under a label unique to it
//! (`<label> #<n>`) before the node is asked, and as `bought` with its ID after; a 400 to
//! 405 or 429 answer makes it `refused`, which spends nothing and holds the next purchase
//! back [`REFUSED_GAP`] seconds. No purchase starts while one is pending. A run
//! that finds a pending purchase looks its label up among the node's batches (and a batch
//! the node learned of from the chain alone, of its depth and lifetime, bought at or after
//! the request, labelled `recovered` or not at all): found, it is bought; not found within
//! the request's own wait and [`USABLE_WAIT`] more, it counts
//! against the budget as spent (the node may still have sent its transaction) and is not
//! looked for again. So a crash costs at most one batch more, never an unbounded number.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use alloy::primitives::B256;
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::swarm::bee::{BatchInfo, Bee, Refused};
use crate::swarm::postage::{PLUR_PER_BZZ, amount_for, cost_plur, format_bzz};

/// PLUR as xBZZ, for messages ([`format_bzz`], rounded up).
fn bzz(plur: u128) -> String {
    format_bzz(plur).replace(" BZZ", " xBZZ")
}

/// The deepest batch the manager buys (`.claude/agent/postage.md`, rule 3), not to be
/// confused with `swarm::postage::DEEPEST`, the deepest any batch can be.
pub const DEEPEST: u8 = 20;
/// Gnosis Chain, where Swarm mainnet's batches are bought.
const GNOSIS_CHAIN: u64 = 100;
/// The longest lifetime it buys, in days.
pub const MAX_DAYS: f64 = 14.0;
/// Never two purchases closer than this, in hours (`.claude/agent/postage.md`, rule 3).
pub const MIN_GAP_HOURS: f64 = 6.0;
/// xDAI (wei) the node wallet holds at least before a purchase: its two transactions'
/// gas, with room (0.001 xDAI; a purchase costs some 0.0001 on Gnosis Chain).
pub const MIN_GAS_WEI: u128 = 1_000_000_000_000_000;
/// The wallet warning: fewer purchases than this left in it.
pub const WARN_PURCHASES: u128 = 10;
/// How long a new batch may take to become usable before the purchase counts as failed.
const USABLE_WAIT: Duration = Duration::from_secs(900);
/// Between two looks at a batch, at most: the fill grows by one record at a time.
const LOOK_EVERY: Duration = Duration::from_secs(60);
/// A current batch found healthy this recently is used while the node cannot be asked.
const GRACE: Duration = Duration::from_secs(600);
/// A refused purchase holds the next one back this long (seconds): a node that keeps
/// refusing is not asked once per record.
const REFUSED_GAP: u64 = 600;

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
            (17..=DEEPEST).contains(&self.depth),
            "rolling batches: depth {} is not between 17 and {DEEPEST}",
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
            self.min_gap_hours >= MIN_GAP_HOURS && self.min_gap_hours < self.days * 24.0,
            "rolling batches: {} hours between purchases: at least {MIN_GAP_HOURS} (the rule), and \
             less than a {}-day batch",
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Status {
    /// Asked for; the answer was not recorded.
    Pending,
    Bought,
    /// Pending, and the node held no batch of it within the request's wait and
    /// [`USABLE_WAIT`] more: maybe
    /// paid, never usable.
    Unknown,
    /// Bought, and never usable within [`USABLE_WAIT`], or reported mutable: paid, not used.
    Failed,
    /// Answered 400 to 405 or 429: the node sent no transaction. Spends nothing; holds the
    /// next purchase back [`REFUSED_GAP`] seconds.
    Refused,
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
    /// The node's block when it was asked: a batch it learned of from the chain alone is
    /// taken for this purchase only if bought at or after it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    block: Option<u64>,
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

/// The calendar date (UTC) of a Unix time, `(year, month, day)` (H. Hinnant's
/// `civil_from_days`).
pub(crate) fn civil_date(unix: u64) -> (i64, u32, u32) {
    let z = (unix / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// The calendar month (UTC) of a Unix time, `(year, month)`.
fn year_month(unix: u64) -> (i64, u32) {
    let (year, month, _) = civil_date(unix);
    (year, month)
}

/// What the purchases spent in the 24 hours before `now` and in `now`'s calendar month.
fn spent(purchases: &[Purchase], now: u64) -> (u128, u128) {
    let month = year_month(now);
    let paid = purchases.iter().filter(|p| p.status != Status::Refused);
    paid.fold((0u128, 0u128), |(d, m), p| {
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
    /// The node answered: not usable (yet).
    NotYet,
    Bad(String),
    /// The node could not be asked; says nothing of the batch.
    Unreachable(String),
}

/// Why a purchase at `now` would come too soon after the last one, if it would.
fn too_soon(s: &Settings, ledger: &Ledger, now: u64) -> Option<String> {
    if let Some(r) = ledger
        .purchases
        .iter()
        .filter(|p| p.status == Status::Refused)
        .map(|p| p.at)
        .max()
        && now.saturating_sub(r) < REFUSED_GAP
    {
        return Some(format!(
            "the node refused a purchase {} s ago; asked again {} minutes after a refusal",
            now.saturating_sub(r),
            REFUSED_GAP / 60
        ));
    }
    let last = ledger
        .purchases
        .iter()
        .filter(|p| p.status != Status::Refused)
        .map(|p| p.at)
        .max()?;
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
fn healthy(s: &Settings, info: &BatchInfo) -> bool {
    let fill = info.utilization as f64 / info.bucket_capacity().max(1) as f64;
    info.exists
        && info.usable
        && info.immutable == Some(true)
        && info.ttl as f64 > s.renew_days * 86_400.0
        && fill < s.renew_fill
}

/// Whether it can still take a record at all, a refused purchase notwithstanding: usable,
/// immutable, an hour left, and two free chunks in its fullest bucket.
fn usable_still(info: &BatchInfo) -> bool {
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
    /// When the current batch was last looked at, and found able to take records.
    looked: Option<Instant>,
    /// When it was last found healthy.
    healthy_at: Option<Instant>,
    /// The node's chain fits the block time ([`Rolling::check_chain`]).
    chain_checked: bool,
    /// The purchase under way: its number, and the task that asks the node.
    buying: Option<(u64, tokio::task::JoinHandle<Result<B256>>)>,
    /// A bought batch the node answered "not usable" for, and since when (this run).
    waiting: Option<(B256, Instant)>,
    /// When it was last logged that the node could not list its batches.
    list_warned: Option<Instant>,
    /// When the node last did not say its chain, or said one that does not fit: purchases are
    /// held back for LOOK_EVERY from then, and the wallet is asked again after it.
    chain_warned: Option<Instant>,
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
                healthy_at: None,
                chain_checked: false,
                buying: None,
                waiting: None,
                list_warned: None,
                chain_warned: None,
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

    /// The batch to stamp records with now. Never waits for a purchase or a new batch: one
    /// that runs low starts the next purchase, and a bought one is switched to once the node
    /// finds it usable. An error: no batch can take records now (the record is dropped).
    pub async fn batch(&self) -> Result<B256> {
        let mut guard = self.inner.lock().await;
        let inner = &mut *guard;
        // Stamping with the current batch needs no chain check, a purchase does (`buy` checks
        // it first): a node that cannot say is asked again once per LOOK_EVERY, not at every
        // record, and the record goes on with the current batch (issue 177).
        if !inner.chain_checked && inner.chain_warned.is_none_or(|t| t.elapsed() >= LOOK_EVERY) {
            match self.bee.wallet_funds().await {
                Ok(funds) => self.chain_fits(inner, funds.chain)?,
                Err(e) => {
                    inner.chain_warned = Some(Instant::now());
                    warn!(
                        "rolling batches ({}): the node did not say its chain ({e:#}); asked \
                         again at a record after {} s, and before any purchase",
                        self.settings.label,
                        LOOK_EVERY.as_secs()
                    );
                }
            }
        }
        self.collect(inner).await?;
        if let (Some(b), Some(t)) = (inner.ledger.current, inner.looked)
            && t.elapsed() < LOOK_EVERY
        {
            return Ok(b);
        }
        // False: a purchase is pending and the node could not list its batches. Not asked while
        // a purchase is under way (true then): that branch below comes before the pending one.
        let listed = inner.buying.is_some()
            || self
                .settle_pending(&mut inner.ledger, &mut inner.list_warned)
                .await?;
        // The current batch as the node sees it. A node that cannot be asked says nothing of
        // it: never a reason to buy.
        let current = match inner.ledger.current {
            Some(b) => match self.bee.batch_answer(&b).await {
                Ok(i) => i.map(|i| (b, i)),
                // Found healthy a few minutes ago: still used.
                Err(e) if inner.healthy_at.is_some_and(|t| t.elapsed() < GRACE) => {
                    // Asked again after LOOK_EVERY, not once per record.
                    inner.looked = Some(Instant::now());
                    warn!(
                        "rolling batches: the node could not be asked about {b} ({e:#}); \
                         still stamping with it"
                    );
                    return Ok(b);
                }
                Err(e) => {
                    return Err(e.context(format!(
                        "rolling batches: the node could not be asked about the current batch {b}"
                    )));
                }
            },
            None => None,
        };
        if let Some((b, info)) = &current
            && healthy(&self.settings, info)
        {
            inner.looked = Some(Instant::now());
            inner.healthy_at = inner.looked;
            return Ok(*b);
        }
        // Found otherwise: no grace for it any more.
        inner.healthy_at = None;
        // The current one may still take records while the next is bought or made usable.
        let fallback = current.filter(|(_, info)| usable_still(info));
        let (switched, why, expected) = if let Some(n) = unused(&inner.ledger) {
            match self.switch(inner, n).await {
                Ok(Some(x)) => (Some(x), String::new(), true),
                Ok(None) => (None, format!("{n} is not usable yet"), true),
                Err(e) => (None, format!("{e:#}"), false),
            }
        } else if inner.buying.is_some() {
            (None, "a purchase is under way".to_string(), true)
        } else if inner
            .ledger
            .purchases
            .iter()
            .any(|p| p.status == Status::Pending)
        {
            if listed {
                let why = "a purchase is pending; its batch is looked for on the node";
                (None, why.to_string(), true)
            } else {
                // Expected for this log: settle_pending warns of the failing list.
                let why = "a purchase is pending and the node cannot list its batches: no \
                           purchase starts until it lists them and the pending one is settled";
                (None, why.to_string(), true)
            }
        } else if let Some(why) = too_soon(&self.settings, &inner.ledger, now()) {
            (None, why, false)
        } else if inner.chain_warned.is_some_and(|t| t.elapsed() < LOOK_EVERY) {
            // Not asked again before LOOK_EVERY is over (`buy` would ask at once).
            // Warned of above, once per LOOK_EVERY.
            let why = "the node did not say its chain, or it did not fit: no purchase starts \
                       until it says one that fits";
            (None, why.to_string(), true)
        } else {
            match self.buy(inner).await {
                Ok(()) => (None, "a purchase is under way".to_string(), true),
                Err(e) => (None, format!("{e:#}"), false),
            }
        };
        let out = match (switched, fallback) {
            (Some(x), _) => Ok(x),
            (None, Some((b, info))) => {
                let msg = format!(
                    "rolling batches ({}): {why}; going on with {b}, {:.1} days and {} of {} \
                     chunks in its fullest bucket",
                    self.settings.label,
                    info.ttl as f64 / 86_400.0,
                    info.utilization,
                    info.bucket_capacity()
                );
                if expected {
                    info!("{msg}");
                } else {
                    warn!("{msg}");
                }
                Ok(b)
            }
            (None, None) => Err(anyhow::anyhow!(
                "rolling batches ({}): no batch can take records now: {why}",
                self.settings.label
            )),
        };
        if out.is_ok() {
            inner.looked = Some(Instant::now());
        }
        out
    }

    /// Records the answer of a purchase whose task has ended.
    async fn collect(&self, inner: &mut Inner) -> Result<()> {
        if !inner.buying.as_ref().is_some_and(|(_, h)| h.is_finished()) {
            return Ok(());
        }
        let Some((n, handle)) = inner.buying.take() else {
            return Ok(());
        };
        let answer = handle
            .await
            .unwrap_or_else(|e| Err(anyhow::anyhow!("the purchase's task: {e}")));
        let Some(p) = inner.ledger.purchases.iter_mut().find(|p| p.n == n) else {
            bail!("rolling batches: purchase #{n} is not in the ledger");
        };
        match answer {
            Ok(id) => {
                p.batch = Some(id);
                p.status = Status::Bought;
                info!("rolling batches: bought {} as {id}", p.label);
            }
            Err(e) if e.downcast_ref::<Refused>().is_some() => {
                p.status = Status::Refused;
                // The hold after a refusal counts from its answer.
                p.at = now();
                warn!("rolling batches: purchase {} {e:#}; nothing spent", p.label);
            }
            Err(e) => warn!(
                "rolling batches: purchase {}: {e:#}; left pending, looked for on the node",
                p.label
            ),
        }
        self.save(&inner.ledger)
    }

    /// Settles purchases a crash or a lost answer left pending: by their label among the
    /// node's batches, or as the one batch the node holds that no purchase names, of their
    /// depth and no longer lived than they were bought for (a node that learns of its own
    /// purchase from the chain lists it under a label of its own).
    ///
    /// A node that cannot list its batches says nothing of the current one: it is still asked
    /// about, and a purchase left pending holds the next one back (and stays pending: whether
    /// it was bought is not known), so that failure is logged, once per [`LOOK_EVERY`], and
    /// is no error: false is returned.
    async fn settle_pending(
        &self,
        ledger: &mut Ledger,
        warned: &mut Option<Instant>,
    ) -> Result<bool> {
        let open = |p: &Purchase| p.status == Status::Pending;
        if !ledger.purchases.iter().any(open) {
            return Ok(true);
        }
        let stamps = match self.bee.stamps().await {
            Ok(s) => {
                *warned = None;
                s
            }
            Err(e) => {
                if warned.is_none_or(|t| t.elapsed() >= LOOK_EVERY) {
                    *warned = Some(Instant::now());
                    warn!(
                        "rolling batches: the node could not list its batches ({e:#}); \
                         no purchase starts until it lists them and the pending one is \
                         settled"
                    );
                }
                return Ok(false);
            }
        };
        let bought_for = (self.settings.days * 86_400.0) as i64;
        for i in 0..ledger.purchases.len() {
            if !open(&ledger.purchases[i]) {
                continue;
            }
            let named: std::collections::HashSet<B256> =
                ledger.purchases.iter().filter_map(|p| p.batch).collect();
            let p = &ledger.purchases[i];
            // A batch of this purchase lives at most what it was bought for (10 % more for a
            // falling price), and at least 70 % of what is left of it; one whose lifetime the
            // node does not know (-1) is not taken.
            let left = bought_for - now().saturating_sub(p.at) as i64;
            let (lo, hi) = (left * 7 / 10, bought_for * 11 / 10);
            let by_label = stamps.iter().find(|s| s.label == p.label);
            let strays: Vec<_> = stamps
                .iter()
                .filter(|s| {
                    !named.contains(&s.batch_id)
                        && s.depth == p.depth
                        && s.immutable == Some(true)
                        && s.ttl <= hi
                        && s.ttl >= lo.max(1)
                        // Bee's label for a batch it learned of from the chain alone.
                        && (s.label.is_empty() || s.label == "recovered")
                        // Bought at or after the request (a ledger from before the block was
                        // recorded: by the lifetime alone).
                        && match (s.block_number, p.block) {
                            (Some(b), Some(a)) => b >= a,
                            (_, None) => true,
                            (None, Some(_)) => false,
                        }
                })
                .collect();
            let found = by_label.or(match strays.as_slice() {
                [one] => Some(*one),
                _ => None,
            });
            let p = &mut ledger.purchases[i];
            match found {
                Some(s) => {
                    p.batch = Some(s.batch_id);
                    p.status = Status::Bought;
                    info!(
                        "rolling batches: purchase {} found: {} (listed as {:?})",
                        p.label, s.batch_id, s.label
                    );
                }
                // A node lists a batch once it has seen its purchase on chain: looked for
                // again until the request's own wait and the wait for a new batch are over.
                None if now().saturating_sub(p.at)
                    < crate::swarm::bee::BUY_WAIT.as_secs() + USABLE_WAIT.as_secs() => {}
                None => {
                    p.status = Status::Unknown;
                    warn!(
                        "rolling batches: purchase {} was asked for and the node holds no \
                         batch of it; counted as spent",
                        p.label
                    );
                }
            }
        }
        self.save(ledger)?;
        Ok(true)
    }

    /// [`Rolling::check_chain`], recorded: checked from then on, and a recovery after a node
    /// that did not say logged.
    fn chain_fits(&self, inner: &mut Inner, chain: u64) -> Result<()> {
        self.check_chain(chain)?;
        inner.chain_checked = true;
        if inner.chain_warned.take().is_some() {
            info!(
                "rolling batches ({}): the node says its chain, and it fits, again",
                self.settings.label
            );
        }
        Ok(())
    }

    /// The lifetime is right only with the chain's own block time: checked at the first
    /// call where the node answers, not first at a purchase days later, and always before
    /// one.
    fn check_chain(&self, chain: u64) -> Result<()> {
        let s = &self.settings;
        match chain {
            crate::swarm::bee::BEE_FACTORY_CHAIN => {}
            GNOSIS_CHAIN => ensure!(
                s.block_secs == crate::swarm::postage::GNOSIS_BLOCK_SECS,
                "--rolling-block-secs {} on Gnosis Chain, whose blocks are {} s: {} days \
                 would buy another lifetime",
                s.block_secs,
                crate::swarm::postage::GNOSIS_BLOCK_SECS,
                s.days
            ),
            other => bail!("the node buys on chain {other}, whose block time is not known here"),
        }
        Ok(())
    }

    /// [`Rolling::buy`] now, whatever the current batch (tests).
    #[cfg(test)]
    async fn buy_now_for_test(&self) -> Result<()> {
        let mut guard = self.inner.lock().await;
        self.buy(&mut guard).await
    }

    /// Starts the purchase of the next batch within the budget, recorded as pending first;
    /// [`Rolling::collect`] records its answer, [`Rolling::switch`] makes it current.
    async fn buy(&self, inner: &mut Inner) -> Result<()> {
        let s = &self.settings;
        // The chain first, at every purchase, before its block time is used: the node behind
        // --bee may have changed since the run's first check.
        // A failure holds the next purchase back for LOOK_EVERY (the gate in `batch`).
        let checked = match self.bee.wallet_funds().await {
            Ok(funds) => self.chain_fits(inner, funds.chain).map(|()| funds),
            Err(e) => Err(e),
        };
        let funds = match checked {
            Ok(funds) => funds,
            Err(e) => {
                inner.chain_warned = Some(Instant::now());
                return Err(e);
            }
        };
        let chain = self.bee.chain_state().await?;
        ensure!(
            chain.current_price > 0,
            "the node reports a storage price of 0; nothing is bought on it"
        );
        let secs = (s.days * 86_400.0).ceil() as u64;
        let blocks = secs.div_ceil(s.block_secs);
        if let Some(min) = chain.minimum_validity_blocks {
            ensure!(
                blocks > min,
                "{} days are {blocks} blocks of {} s, not more than the {min} the contract \
                 asks of a new batch",
                s.days,
                s.block_secs
            );
        }
        let amount = amount_for(chain.current_price, secs, s.block_secs);
        let cost = cost_plur(amount, s.depth);
        ensure!(
            funds.native >= MIN_GAS_WEI,
            "the node wallet holds {} wei of xDAI, less than the {MIN_GAS_WEI} kept for a \
             purchase's gas: fund the node's wallet with xDAI",
            funds.native
        );
        let wallet = funds.bzz;
        let t = now();
        let ledger = &mut inner.ledger;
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
            block: Some(chain.block),
            status: Status::Pending,
        });
        // Not saved: never asked for, and not kept in memory either.
        if let Err(e) = self.save(ledger) {
            ledger.purchases.pop();
            return Err(e);
        }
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
            bzz(left)
        );
        let (bee, depth) = (self.bee.clone(), s.depth);
        let task = tokio::spawn(async move { bee.buy_batch(amount, depth, &label).await });
        inner.buying = Some((n, task));
        Ok(())
    }

    /// What the node says of bought batch `id` now.
    async fn look(&self, id: B256) -> Look {
        match self.bee.batch_answer(&id).await {
            Err(e) => Look::Unreachable(format!("{e:#}")),
            Ok(Some(info)) if info.usable && info.immutable != Some(true) => {
                Look::Bad(format!("the node bought {id} as a mutable batch"))
            }
            Ok(Some(info)) if info.usable => Look::Usable,
            // Not seen yet (404), or not usable yet (400, or `usable: false`).
            Ok(_) => Look::NotYet,
        }
    }

    /// Makes bought batch `n` the current one if the node finds it usable now (`None`: not
    /// yet). One the node has answered "not usable" for over [`USABLE_WAIT`], counted both
    /// from its purchase and from the first such answer of this run, or that is mutable, is
    /// marked failed, so that a later purchase can follow it.
    async fn switch(&self, inner: &mut Inner, n: B256) -> Result<Option<B256>> {
        let why = match self.look(n).await {
            Look::Usable => {
                inner.waiting = None;
                return self.make_current(&mut inner.ledger, n).map(Some);
            }
            Look::Unreachable(e) => {
                warn!("rolling batches: the node could not be asked about {n}: {e}");
                return Ok(None);
            }
            Look::NotYet => {
                let since = match inner.waiting {
                    Some((b, t)) if b == n => t,
                    _ => inner.waiting.insert((n, Instant::now())).1,
                };
                let at = inner
                    .ledger
                    .purchases
                    .iter()
                    .find(|p| p.batch == Some(n))
                    .map_or(0, |p| p.at);
                if now().saturating_sub(at) < USABLE_WAIT.as_secs() || since.elapsed() < USABLE_WAIT
                {
                    return Ok(None);
                }
                format!(
                    "{n} is not usable {} minutes after its purchase",
                    USABLE_WAIT.as_secs() / 60
                )
            }
            Look::Bad(why) => why,
        };
        inner.waiting = None;
        if let Some(p) = inner
            .ledger
            .purchases
            .iter_mut()
            .find(|p| p.batch == Some(n))
        {
            p.status = Status::Failed;
        }
        self.save(&inner.ledger)?;
        bail!("{why}; counted as spent, not used");
    }

    /// Tests: the next call looks at the node again.
    #[cfg(test)]
    async fn forget_look(&self) {
        self.inner.lock().await.looked = None;
    }

    #[cfg(test)]
    async fn ledger(&self) -> Ledger {
        self.inner.lock().await.ledger.clone()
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
            block: None,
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
            Settings {
                min_gap_hours: 5.0,
                ..settings()
            },
        ] {
            assert!(bad.check().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_batch_is_renewed_before_it_runs_low() {
        let s = settings();
        let info = |ttl_days: f64, used: u64| BatchInfo {
            batch_id: B256::ZERO,
            usable: true,
            ttl: (ttl_days * 86_400.0) as i64,
            immutable: Some(true),
            depth: 17,
            bucket_depth: 16,
            utilization: used,
            label: String::new(),
            exists: true,
            block_number: None,
        };
        assert!(healthy(&s, &info(3.0, 0)));
        assert!(!healthy(&s, &info(0.9, 0)), "under a day");
        assert!(!healthy(&s, &info(3.0, 2)), "a full bucket of 2");
        assert!(usable_still(&info(0.9, 0)));
        assert!(!usable_still(&info(0.01, 0)));
        assert!(!usable_still(&info(3.0, 1)), "one free chunk is not two");
        let mutable = BatchInfo {
            immutable: Some(false),
            ..info(3.0, 0)
        };
        assert!(!healthy(&s, &mutable) && !usable_still(&mutable));
    }

    /// A Bee node that sells batches: what it answers a purchase with, and the requests it
    /// got.
    mod node {
        use super::*;
        use axum::extract::{Path, State};
        use axum::http::StatusCode;
        use axum::response::{IntoResponse, Response};
        use std::sync::{Arc, Mutex};

        #[derive(Clone, Copy, PartialEq)]
        pub enum Sale {
            /// Bought, answered.
            Sell,
            /// 400: nothing sent.
            Refuse,
            /// Bought, listed under "recovered", answered 500.
            LoseAnswer,
            /// Bought as a mutable batch.
            Mutable,
        }

        pub struct Node {
            pub sale: Sale,
            pub batches: Vec<serde_json::Value>,
            pub posts: u32,
            /// `GET /stamps/{id}` answers 500.
            pub down: bool,
            /// `GET /stamps` answers 500.
            pub list_down: bool,
            /// `GET /wallet`'s chain.
            pub chain: u64,
            /// `GET /wallet` answers 500.
            pub wallet_down: bool,
        }

        pub type Shared = Arc<Mutex<Node>>;

        pub fn batch(id: B256, label: &str, ttl: i64, immutable: bool) -> serde_json::Value {
            serde_json::json!({
                "batchID": alloy::hex::encode(id), "usable": true, "batchTTL": ttl,
                "immutableFlag": immutable, "depth": 17, "bucketDepth": 16,
                "utilization": 0, "label": label, "exists": true, "blockNumber": BLOCK,
            })
        }

        /// The block the node is at, and buys at.
        pub const BLOCK: u64 = 1000;

        pub async fn start(sale: Sale, batches: Vec<serde_json::Value>) -> (Bee, Shared) {
            let node = Arc::new(Mutex::new(Node {
                sale,
                batches,
                posts: 0,
                down: false,
                list_down: false,
                chain: 1337,
                wallet_down: false,
            }));
            async fn stamps(State(n): State<Shared>) -> Response {
                let n = n.lock().unwrap();
                if n.list_down {
                    return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                }
                let list = n.batches.clone();
                axum::Json(serde_json::json!({ "stamps": list })).into_response()
            }
            async fn one(State(n): State<Shared>, Path(id): Path<String>) -> Response {
                let n = n.lock().unwrap();
                if n.down {
                    return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                }
                match n.batches.iter().find(|b| b["batchID"] == id) {
                    Some(b) => axum::Json(b.clone()).into_response(),
                    None => StatusCode::NOT_FOUND.into_response(),
                }
            }
            async fn chainstate() -> Response {
                axum::Json(serde_json::json!({
                    "block": BLOCK, "currentPrice": "10", "minimumValidityBlocks": 17280,
                }))
                .into_response()
            }
            async fn wallet(State(n): State<Shared>) -> Response {
                let (chain, down) = {
                    let n = n.lock().unwrap();
                    (n.chain, n.wallet_down)
                };
                if down {
                    return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                }
                axum::Json(serde_json::json!({
                    "bzzBalance": "100000000000000000",
                    "nativeTokenBalance": "1000000000000000000",
                    "chainID": chain,
                }))
                .into_response()
            }
            async fn buy(
                State(n): State<Shared>,
                Path((_amount, _depth)): Path<(String, u8)>,
                axum::extract::Query(q): axum::extract::Query<
                    std::collections::HashMap<String, String>,
                >,
            ) -> Response {
                let mut n = n.lock().unwrap();
                n.posts += 1;
                let id = B256::repeat_byte(0x40 + n.posts as u8);
                let label = q.get("label").cloned().unwrap_or_default();
                match n.sale {
                    Sale::Refuse => StatusCode::BAD_REQUEST.into_response(),
                    Sale::LoseAnswer => {
                        n.batches.push(batch(id, "recovered", 4 * 86_400, true));
                        StatusCode::INTERNAL_SERVER_ERROR.into_response()
                    }
                    sale => {
                        n.batches
                            .push(batch(id, &label, 4 * 86_400, sale != Sale::Mutable));
                        (
                            StatusCode::CREATED,
                            axum::Json(serde_json::json!({ "batchID": alloy::hex::encode(id) })),
                        )
                            .into_response()
                    }
                }
            }
            let app = axum::Router::new()
                .route("/stamps", axum::routing::get(stamps))
                .route("/stamps/{id}", axum::routing::get(one))
                .route("/stamps/{amount}/{depth}", axum::routing::post(buy))
                .route("/chainstate", axum::routing::get(chainstate))
                .route("/wallet", axum::routing::get(wallet))
                .with_state(node.clone());
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/", listener.local_addr().unwrap());
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let bee = Bee::new(url.parse().unwrap()).unwrap().with_retries(1);
            (bee, node)
        }
    }

    /// A directory of its own, removed when dropped.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let d =
                std::env::temp_dir().join(format!("rolling-test-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            Self(d)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn wallet_only() -> Settings {
        Settings {
            per_day: None,
            per_month: None,
            floor: 0,
            ..settings()
        }
    }

    /// Calls [`Rolling::batch`] until it gives a batch (the purchase runs in its own task).
    async fn until_a_batch(r: &Rolling) -> B256 {
        for _ in 0..100 {
            if let Ok(b) = r.batch().await {
                return b;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("no batch");
    }

    #[tokio::test]
    async fn the_first_batch_is_bought_once_and_never_waited_for() {
        let dir = TempDir::new("1");
        let (bee, node) = node::start(node::Sale::Sell, vec![]).await;
        let r = Rolling::open(bee, dir.path(), "t", wallet_only()).unwrap();
        // The first call starts the purchase and returns at once: this record is dropped.
        let e = r.batch().await.unwrap_err();
        assert!(
            format!("{e:#}").contains("no batch can take records now"),
            "{e:#}"
        );
        let b = until_a_batch(&r).await;
        assert_eq!(node.lock().unwrap().posts, 1);
        let l = r.ledger().await;
        assert_eq!(l.current, Some(b));
        assert_eq!(l.purchases[0].status, Status::Bought);
        assert!(r.is_ours(&b));
        // Healthy: nothing more is bought.
        r.forget_look().await;
        assert_eq!(r.batch().await.unwrap(), b);
        assert_eq!(node.lock().unwrap().posts, 1);
    }

    #[tokio::test]
    async fn a_current_batch_the_node_cannot_be_asked_about_buys_nothing() {
        let dir = TempDir::new("2");
        let (bee, node) = node::start(node::Sale::Sell, vec![]).await;
        let r = Rolling::open(bee, dir.path(), "t", wallet_only()).unwrap();
        let b = until_a_batch(&r).await;
        node.lock().unwrap().down = true;
        r.forget_look().await;
        let e = r.batch().await.unwrap_err();
        assert!(format!("{e:#}").contains("could not be asked"), "{e:#}");
        assert_eq!(node.lock().unwrap().posts, 1);
        assert_eq!(r.ledger().await.current, Some(b));
    }

    #[tokio::test]
    async fn a_pending_purchase_the_node_cannot_list_keeps_the_current_batch() {
        let dir = TempDir::new("pending-list-down");
        let (bee, node) = node::start(node::Sale::Sell, vec![]).await;
        let r = Rolling::open(bee, dir.path(), "t", wallet_only()).unwrap();
        let b = until_a_batch(&r).await;
        // A purchase a crash left pending, and a node whose batch list fails.
        {
            let mut inner = r.inner.lock().await;
            let mut p = inner.ledger.purchases[0].clone();
            p.n += 1;
            p.label = "t #2".into();
            p.batch = None;
            p.status = Status::Pending;
            inner.ledger.purchases.push(p);
        }
        node.lock().unwrap().list_down = true;
        let ttl = node.lock().unwrap().batches[0]["batchTTL"].clone();
        r.forget_look().await;
        // The healthy current batch is still used, and nothing is bought.
        assert_eq!(r.batch().await.unwrap(), b);
        assert_eq!(node.lock().unwrap().posts, 1);
        assert_eq!(r.ledger().await.purchases[1].status, Status::Pending);
        // Running low past the gap: the pending purchase still holds the next one back, and
        // the current batch goes on while it can.
        {
            let mut inner = r.inner.lock().await;
            for p in &mut inner.ledger.purchases {
                p.at -= 7 * 3600;
            }
        }
        node.lock().unwrap().batches[0]["batchTTL"] = serde_json::json!(80_000);
        let warned = r.inner.lock().await.list_warned;
        assert!(warned.is_some());
        r.forget_look().await;
        assert_eq!(r.batch().await.unwrap(), b);
        assert_eq!(node.lock().unwrap().posts, 1);
        assert_eq!(r.ledger().await.purchases[1].status, Status::Pending);
        // Logged once per LOOK_EVERY, not once per record.
        assert_eq!(r.inner.lock().await.list_warned, warned);
        // The node cannot be asked at all: found healthy just now, the batch is still used.
        node.lock().unwrap().batches[0]["batchTTL"] = ttl.clone();
        r.forget_look().await;
        assert_eq!(r.batch().await.unwrap(), b);
        node.lock().unwrap().down = true;
        r.forget_look().await;
        assert_eq!(r.batch().await.unwrap(), b);
        assert_eq!(node.lock().unwrap().posts, 1);
        node.lock().unwrap().down = false;
        // Run out: the record is dropped, and the error names the failing list.
        node.lock().unwrap().batches[0]["batchTTL"] = serde_json::json!(600);
        r.forget_look().await;
        let e = format!("{:#}", r.batch().await.unwrap_err());
        assert!(e.contains("cannot list its batches"), "{e}");
        assert_eq!(node.lock().unwrap().posts, 1);
        node.lock().unwrap().batches[0]["batchTTL"] = serde_json::json!(80_000);
        // A list the node answers again resets it.
        node.lock().unwrap().list_down = false;
        r.forget_look().await;
        r.batch().await.unwrap();
        assert_eq!(r.inner.lock().await.list_warned, None);
    }

    #[tokio::test]
    async fn a_refused_purchase_spends_nothing_and_holds_back_minutes_only() {
        let dir = TempDir::new("refused");
        let (bee, node) = node::start(node::Sale::Refuse, vec![]).await;
        let r = Rolling::open(bee, dir.path(), "t", wallet_only()).unwrap();
        assert!(r.batch().await.is_err());
        // Its answer is collected by a later call, which does not ask again at once.
        for _ in 0..20 {
            tokio::time::sleep(Duration::from_millis(20)).await;
            assert!(r.batch().await.is_err());
        }
        assert_eq!(node.lock().unwrap().posts, 1);
        let mut l = r.ledger().await;
        assert_eq!(l.purchases[0].status, Status::Refused);
        assert_eq!(spent(&l.purchases, now()), (0, 0));
        // Ten minutes on, it asks again: the six hours' gap does not count a refusal.
        l.purchases[0].at -= REFUSED_GAP;
        r.inner.lock().await.ledger = l;
        node.lock().unwrap().sale = node::Sale::Sell;
        let b = until_a_batch(&r).await;
        assert_eq!(node.lock().unwrap().posts, 2);
        assert_eq!(r.ledger().await.current, Some(b));
    }

    #[tokio::test]
    async fn a_lost_answer_is_found_on_the_node_and_never_bought_twice() {
        let dir = TempDir::new("4");
        // Batches that are not the lost purchase, never taken for it: the owner's long-lived
        // one; another job's rolling batch, labelled; one of this lifetime bought before it.
        let owners = node::batch(B256::repeat_byte(9), "", 300 * 86_400, true);
        let other = node::batch(B256::repeat_byte(8), "head rolling #1", 4 * 86_400, true);
        let mut older = node::batch(B256::repeat_byte(7), "", 4 * 86_400 - 60, true);
        older["blockNumber"] = serde_json::json!(node::BLOCK - 10);
        let (bee, node) = node::start(node::Sale::LoseAnswer, vec![owners, other, older]).await;
        let r = Rolling::open(bee, dir.path(), "t", wallet_only()).unwrap();
        let b = until_a_batch(&r).await;
        assert_eq!(node.lock().unwrap().posts, 1, "pending: no second purchase");
        assert_eq!(b, B256::repeat_byte(0x41));
        assert_eq!(r.ledger().await.purchases[0].status, Status::Bought);
    }

    #[tokio::test]
    async fn a_block_time_not_the_chains_buys_nothing() {
        let dir = TempDir::new("blocks");
        let (bee, node) = node::start(node::Sale::Sell, vec![]).await;
        node.lock().unwrap().chain = 100;
        let r = Rolling::open(
            bee,
            dir.path(),
            "t",
            Settings {
                block_secs: 1,
                ..wallet_only()
            },
        )
        .unwrap();
        let e = r.batch().await.unwrap_err();
        assert!(
            format!("{e:#}").contains("--rolling-block-secs 1 on Gnosis Chain"),
            "{e:#}"
        );
        assert_eq!(node.lock().unwrap().posts, 0);
        assert!(r.ledger().await.purchases.is_empty());
        // Gnosis Chain's own 5 s buys.
        let (bee, node) = node::start(node::Sale::Sell, vec![]).await;
        node.lock().unwrap().chain = 100;
        let dir5 = TempDir::new("blocks5");
        let r = Rolling::open(bee, dir5.path(), "t", wallet_only()).unwrap();
        until_a_batch(&r).await;
        assert_eq!(node.lock().unwrap().posts, 1);
    }

    #[tokio::test]
    async fn a_silent_wallet_stops_purchases_not_the_current_batch() {
        let dir = TempDir::new("wallet");
        let (bee, node) = node::start(node::Sale::Sell, vec![]).await;
        let r = Rolling::open(bee.clone(), dir.path(), "t", wallet_only()).unwrap();
        let b = until_a_batch(&r).await;
        // The node behind --bee changes chain during the run: the next purchase is refused.
        node.lock().unwrap().chain = 7;
        let e = r.buy_now_for_test().await.unwrap_err();
        assert!(format!("{e:#}").contains("chain 7"), "{e:#}");
        assert_eq!(node.lock().unwrap().posts, 1);
        node.lock().unwrap().chain = 1337;
        drop(r);
        // A new run, its first call with `GET /wallet` failing: the current batch is used.
        node.lock().unwrap().wallet_down = true;
        let r = Rolling::open(bee.clone(), dir.path(), "t", wallet_only()).unwrap();
        assert_eq!(r.batch().await.unwrap(), b);
        assert_eq!(node.lock().unwrap().posts, 1);
        // The wallet back on a chain whose block time is not known: no purchase starts, the
        // reason named.
        let dir2 = TempDir::new("wallet2");
        let (bee2, node2) = node::start(node::Sale::Sell, vec![]).await;
        node2.lock().unwrap().wallet_down = true;
        let r = Rolling::open(bee2, dir2.path(), "t", wallet_only()).unwrap();
        // No batch, and the wallet says nothing: no purchase is tried (the gate's reason).
        let e = r.batch().await.unwrap_err();
        assert!(format!("{e:#}").contains("did not say its chain"), "{e:#}");
        {
            let mut n = node2.lock().unwrap();
            n.wallet_down = false;
            n.chain = 7;
        }
        let e = r.buy_now_for_test().await.unwrap_err();
        assert!(format!("{e:#}").contains("chain 7"), "{e:#}");
        assert_eq!(node2.lock().unwrap().posts, 0);
    }

    #[tokio::test]
    async fn a_mutable_batch_is_never_used() {
        let dir = TempDir::new("5");
        let (bee, node) = node::start(node::Sale::Mutable, vec![]).await;
        let r = Rolling::open(bee, dir.path(), "t", wallet_only()).unwrap();
        for _ in 0..20 {
            assert!(r.batch().await.is_err());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let l = r.ledger().await;
        assert_eq!(l.purchases[0].status, Status::Failed);
        assert_eq!(l.current, None);
        // And the gap holds the next purchase back.
        assert_eq!(node.lock().unwrap().posts, 1);
    }

    #[tokio::test]
    async fn a_batch_running_low_is_renewed_once_within_the_gap() {
        let dir = TempDir::new("6");
        let (bee, node) = node::start(node::Sale::Sell, vec![]).await;
        let r = Rolling::open(bee, dir.path(), "t", wallet_only()).unwrap();
        let first = until_a_batch(&r).await;
        // Under a day left: the next one would be due, but the gap holds it back and the
        // first goes on.
        node.lock().unwrap().batches[0]["batchTTL"] = serde_json::json!(80_000);
        r.forget_look().await;
        assert_eq!(r.batch().await.unwrap(), first);
        assert_eq!(node.lock().unwrap().posts, 1);
        // Past the gap (the purchase dated back): bought, and switched to.
        let mut l = r.ledger().await;
        l.purchases[0].at -= 7 * 3600;
        r.inner.lock().await.ledger = l;
        r.forget_look().await;
        assert_eq!(
            r.batch().await.unwrap(),
            first,
            "stamped with the first meanwhile"
        );
        let mut second = first;
        for _ in 0..50 {
            tokio::time::sleep(Duration::from_millis(20)).await;
            r.forget_look().await;
            second = r.batch().await.unwrap();
            if second != first {
                break;
            }
        }
        assert_ne!(second, first);
        assert_eq!(node.lock().unwrap().posts, 2);
    }

    #[tokio::test]
    async fn a_restart_takes_up_a_bought_batch_and_an_unreachable_node_fails_none() {
        let dir = TempDir::new("7");
        let id = B256::repeat_byte(0x41);
        let mut p = bought(now() - 3600, 1);
        p.batch = Some(id);
        let ledger = Ledger {
            current: None,
            purchases: vec![p],
        };
        std::fs::write(
            dir.path().join("rolling-t.json"),
            serde_json::to_vec(&ledger).unwrap(),
        )
        .unwrap();
        let (bee, node) = node::start(
            node::Sale::Sell,
            vec![node::batch(id, "test #1", 3 * 86_400, true)],
        )
        .await;
        node.lock().unwrap().down = true;
        let r = Rolling::open(bee.clone(), dir.path(), "t", wallet_only()).unwrap();
        // An hour after its purchase, and the node does not answer: not failed.
        assert!(r.batch().await.is_err());
        assert_eq!(r.ledger().await.purchases[0].status, Status::Bought);
        node.lock().unwrap().down = false;
        assert_eq!(r.batch().await.unwrap(), id);
        assert_eq!(node.lock().unwrap().posts, 0);
    }
}
