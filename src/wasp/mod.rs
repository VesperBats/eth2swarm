//! Wasp: a fake Bee node (`ethswarm wasp`). It speaks the part of Bee's HTTP API that
//! eth2swarm uses, with Bee 2.8.3's status codes and error bodies, and keeps the chunks in a
//! plain on-disk store ([`store`]) that holds hundreds of millions of them, which bee-factory
//! cannot. Postage batches are simulated ([`batches`]): bought for free, counted per bucket,
//! refused when full, expiring on a simulated chain. Responses can be delayed at random, and a
//! share of them failed, to exercise a client's timeouts and retries.
//!
//! What it serves, and how it differs from Bee, is in `docs/wasp.md`.

pub mod batches;
mod home;
pub mod store;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use alloy::hex;
use alloy::primitives::{Address, B256, Signature};
use anyhow::{Context, Result};
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use serde_json::{Value, json};

use crate::swarm::bmt::{CHUNK_SIZE, cac_address};
use crate::swarm::file::{ChunkSource, chunk_wire, file_tree, read_leaves};
use crate::swarm::postage::bucket;
use crate::swarm::soc::{signing_digest, soc_address};
use batches::{Batches, Chain};
use store::Store;

/// The Bee version Wasp imitates, and its API version.
const BEE_VERSION: &str = "2.8.3-wasp";
const API_VERSION: &str = "8.2.1";
const SPAN: usize = 8;
const SOC_HEADER: usize = 32 + 65;

#[derive(clap::Args, Debug, Clone)]
pub struct Options {
    /// Address to listen on. Wasp has no authentication beyond --write-token. The default port is outside Bee's
    /// (1633 and up) and the patched bee-factory's (1733 and up), so that a URL meant for Wasp
    /// never reaches a real node.
    #[arg(long, default_value = "127.0.0.1:1833")]
    pub listen: SocketAddr,
    /// Take writes on this machine's Tailscale IPv4 address instead (the port from --listen,
    /// whose address must then stay the default 127.0.0.1). With --read-listen, everyone else
    /// reads only.
    #[arg(long)]
    pub tailscale: bool,
    /// A second, read-only listener (chunks, SOCs, bytes, /bzz, stamps, status and the home page by GET or HEAD):
    /// `0.0.0.0:1834` serves reads on every address. It needs a port of its own when it
    /// covers --listen's address. Writes stay on --listen.
    #[arg(long)]
    pub read_listen: Option<SocketAddr>,
    /// Take uploads and purchases on --listen only with `Authorization: Bearer <token>`
    /// (ethswarm's `--bee-token`). Reads need none. Surrounding whitespace is ignored; an empty
    /// token is refused.
    #[arg(long, env = "WASP_WRITE_TOKEN", hide_env_values = true)]
    pub write_token: Option<String>,
    /// Refuse writes (`507`) while less than this share of the data directory's file system is
    /// free, in percent.
    #[arg(long, default_value_t = 10.0)]
    pub min_free_percent: f64,
    /// Directory of the chunk store and the batches (created if missing).
    #[arg(long)]
    pub data: PathBuf,
    /// The chain ID `GET /wallet` reports. 1337 is bee-factory's: eth2swarm's tools then take
    /// Wasp for bee-factory (a default batch). The postage rule (`.claude/agent/postage.md`)
    /// names bee-factory only; see docs/wasp.md.
    #[arg(long, default_value_t = 1337)]
    pub chain_id: u64,
    /// Flush every write to disk before answering (slower; survives a power loss).
    #[arg(long)]
    pub sync: bool,
    /// Delay every response by this many milliseconds, or by a random time in a range:
    /// `200` or `10..500`.
    #[arg(long, value_parser = parse_delay, default_value = "0")]
    pub delay_ms: (u64, u64),
    /// Share of requests (0 to 1) answered with an injected `500 Internal Server Error`
    /// before they are handled: nothing is stored. Purchases (`POST /stamps/{amount}/{depth}`)
    /// are delayed but never failed (docs/wasp.md).
    #[arg(long, default_value_t = 0.0)]
    pub error_rate: f64,
    /// Seed of the random delays and failures (default: the clock).
    #[arg(long)]
    pub seed: Option<u64>,
    /// Seconds per block of the simulated chain (bee-factory's Anvil: 1).
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u64).range(1..))]
    pub block_secs: u64,
    /// Storage price, PLUR per chunk per block (1 to 2^80).
    #[arg(long, default_value_t = 24_000, value_parser = parse_price)]
    pub price: u128,
    /// Blocks a new batch must outlive, as Bee's 24 h minimum validity (Bee derives it from a
    /// 5 s block, also on bee-factory).
    #[arg(long, default_value_t = 17_280)]
    pub minimum_validity_blocks: u64,
    /// Seconds after its purchase before a batch is usable.
    #[arg(long, default_value_t = 0)]
    pub usable_after_secs: u64,
    /// Depth of the immutable batch a new store starts with (30 holds 2^14 chunks per
    /// bucket, room for 200 million chunks spread evenly).
    #[arg(long, default_value_t = 30)]
    pub initial_batch_depth: u8,
    /// Lifetime of the initial batch, in days.
    #[arg(long, default_value_t = 3650)]
    pub initial_batch_days: u64,
    /// Start a new store without a batch.
    #[arg(long)]
    pub no_initial_batch: bool,
    /// The feed manifests of the webapp (ethOnSwarm), comma-separated: the home page links the
    /// newest release this store holds of each. The default is the production feed
    /// (docs/mainnet-run.md); a staging feed is added by naming both.
    #[arg(
        long,
        value_delimiter = ',',
        default_value = "8a7201176f051d2cbb84ab7eccf4d940c9d4b13949fe7fba9f14dd0360e0b251"
    )]
    pub webapp_feed: Vec<B256>,
    /// The largest request body (`POST /bytes`), and the largest file `GET /bytes` and
    /// `GET /bzz` return.
    #[arg(long, default_value_t = 256 << 20)]
    pub max_body_bytes: usize,
}

fn parse_price(s: &str) -> Result<u128, String> {
    match s.parse::<u128>() {
        Ok(0) => Err("the price must be positive".into()),
        // Leaves room in a u128 amount for lifetimes of millions of years.
        Ok(p) if p > 1 << 80 => Err(format!("{p} is above 2^80")),
        Ok(p) => Ok(p),
        Err(e) => Err(e.to_string()),
    }
}

fn parse_delay(s: &str) -> Result<(u64, u64), String> {
    let (lo, hi) = match s.split_once("..") {
        Some((lo, hi)) => (lo, hi),
        None => (s, s),
    };
    let lo: u64 = lo.trim().parse().map_err(|e| format!("{lo}: {e}"))?;
    let hi: u64 = hi.trim().parse().map_err(|e| format!("{hi}: {e}"))?;
    if lo > hi {
        return Err(format!("{lo} is above {hi}"));
    }
    if hi > 3_600_000 {
        return Err(format!("{hi} ms is more than an hour"));
    }
    Ok((lo, hi))
}

/// An error answer in Bee's form, `{"code": …, "message": …}`.
#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub message: String,
}

impl ApiError {
    pub fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.status, self.message)
    }
}

impl std::error::Error for ApiError {}

impl From<std::io::Error> for ApiError {
    fn from(e: std::io::Error) -> Self {
        tracing::error!("store: {e}");
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "wasp: store error")
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(json!({"code": self.status.as_u16(), "message": self.message})),
        )
            .into_response()
    }
}

/// Bee's answer with the status's own text as message.
fn status(code: StatusCode) -> ApiError {
    ApiError::new(code, code.canonical_reason().unwrap_or(""))
}

/// Random delays and failures: SplitMix64, shared by all requests.
struct Chaos {
    state: AtomicU64,
    delay_ms: (u64, u64),
    error_rate: f64,
}

impl Chaos {
    fn next(&self) -> u64 {
        let mut z = self
            .state
            .fetch_add(0x9E37_79B9_7F4A_7C15, Ordering::Relaxed)
            .wrapping_add(0x9E37_79B9_7F4A_7C15);
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// The delay for the next request, and whether it fails.
    fn draw(&self) -> (Duration, bool) {
        let (lo, hi) = self.delay_ms;
        let ms = if hi > lo {
            lo + self.next() % (hi - lo + 1)
        } else {
            lo
        };
        let fail = self.error_rate > 0.0
            && ((self.next() >> 11) as f64 / (1u64 << 53) as f64) < self.error_rate;
        (Duration::from_millis(ms), fail)
    }
}

struct App {
    store: Arc<Store>,
    batches: Batches,
    chaos: Chaos,
    chain_id: u64,
    /// The feed manifests the home page links ([`home`]).
    webapp_feeds: Vec<B256>,
    max_body: usize,
    /// Writes from their stamping on (`Writing::start`, after the request body is read),
    /// including those still running on blocking threads after their client left: the stop
    /// waits for these before saving the counts. Nothing may change the store or the batches
    /// before `Writing::start`.
    writes: Arc<AtomicU64>,
    /// What a write must send as `Authorization`, `Bearer <token>`.
    write_token: Option<String>,
    disk: Disk,
    /// Set at the stop signal: writes are refused from then on.
    stopping: std::sync::atomic::AtomicBool,
}

/// The free-space floor for writes, checked at most once a second.
struct Disk {
    path: PathBuf,
    min_free_percent: f64,
    /// When it was last checked, what it found then, and whether the last check that could
    /// read the free space found it low (a failed check keeps that, so that a flapping read
    /// does not repeat the warning).
    last: std::sync::Mutex<Option<(std::time::Instant, Space, bool)>>,
}

/// What a free-space check found.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Space {
    Enough,
    Low,
    /// The free space could not be read; writes are refused until it can.
    Unknown,
}

impl Disk {
    fn new(path: PathBuf, min_free_percent: f64) -> Self {
        Self {
            path,
            min_free_percent,
            last: Default::default(),
        }
    }

    /// Checks at most once a second, and logs each change of what it finds.
    fn space(&self) -> Space {
        if self.min_free_percent <= 0.0 {
            return Space::Enough;
        }
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, space, _)) = *last
            && at.elapsed() < Duration::from_secs(1)
        {
            return space;
        }
        let was = last.map_or(Space::Enough, |(_, space, _)| space);
        let was_low = last.is_some_and(|(_, _, low)| low);
        let mut low = was_low;
        let space = match free_percent(&self.path) {
            Ok(free) if free < self.min_free_percent => {
                low = true;
                if !was_low || was == Space::Unknown {
                    tracing::warn!(
                        "{free:.1}% of the disk is free, below --min-free-percent {}: refusing writes",
                        self.min_free_percent
                    );
                }
                Space::Low
            }
            Ok(free) => {
                low = false;
                if was != Space::Enough {
                    tracing::info!("{free:.1}% of the disk is free: taking writes again");
                }
                Space::Enough
            }
            Err(e) => {
                if was != Space::Unknown {
                    tracing::error!(
                        "reading the free space of {}: {e}; refusing writes",
                        self.path.display()
                    );
                }
                Space::Unknown
            }
        };
        *last = Some((std::time::Instant::now(), space, low));
        space
    }
}

/// The share of the file system under `path` that unprivileged writes can still use, in percent.
fn free_percent(path: &std::path::Path) -> std::io::Result<f64> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|e| std::io::Error::other(e.to_string()))?;
    let mut st = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `c` is a NUL-terminated path and `st` a buffer statvfs fills on success.
    if unsafe { libc::statvfs(c.as_ptr(), st.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: statvfs returned 0, so it filled `st`.
    let st = unsafe { st.assume_init() };
    if st.f_blocks == 0 {
        return Ok(100.0);
    }
    Ok(st.f_bavail as f64 * 100.0 / st.f_blocks as f64)
}

type Shared = Arc<App>;

/// A write in progress, counted in [`App::writes`] until it is dropped.
struct Writing(Arc<AtomicU64>);

impl Writing {
    /// Every change to the store or the batches starts here, after its request body is read.
    /// It is counted before `stopping` is read, so the stop either waits for it or refuses it.
    fn start(app: &App) -> Result<Self, ApiError> {
        app.writes.fetch_add(1, Ordering::SeqCst);
        let writing = Self(app.writes.clone());
        if app.stopping.load(Ordering::SeqCst) {
            return Err(stopping());
        }
        Ok(writing)
    }
}

fn stopping() -> ApiError {
    ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "wasp: stopping")
}

impl Drop for Writing {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Runs Wasp until Ctrl-C or SIGTERM, then saves the batches' counts.
pub async fn run(opts: Options) -> Result<()> {
    run_until(opts, shutdown).await
}

/// [`run`], stopping when `signal` completes (a second completion gives up at once).
async fn run_until<F, S>(opts: Options, signal: S) -> Result<()>
where
    S: Fn() -> F,
    F: std::future::Future<Output = ()> + Send + 'static,
{
    anyhow::ensure!(
        (0.0..=1.0).contains(&opts.error_rate),
        "--error-rate must be between 0 and 1"
    );
    anyhow::ensure!(
        (0.0..100.0).contains(&opts.min_free_percent),
        "--min-free-percent must be from 0 to below 100"
    );
    let mut opts = opts;
    opts.write_token = opts.write_token.map(|t| t.trim().to_owned());
    anyhow::ensure!(
        opts.write_token.as_deref() != Some(""),
        "--write-token (or WASP_WRITE_TOKEN) is empty"
    );
    if opts.tailscale {
        anyhow::ensure!(
            opts.listen.ip().to_canonical() == std::net::IpAddr::from([127, 0, 0, 1]),
            "--tailscale picks --listen's address itself; give it only a port, as --listen 127.0.0.1:<port>"
        );
        let ip = crate::inspect::tailscale_ip()?;
        opts.listen.set_ip(ip);
    }
    if let Some(read) = opts.read_listen {
        let w = opts.listen;
        let (r_ip, w_ip) = (read.ip().to_canonical(), w.ip().to_canonical());
        anyhow::ensure!(
            read.port() != w.port()
                || w.port() == 0
                || (r_ip != w_ip && !r_ip.is_unspecified() && !w_ip.is_unspecified()),
            "--read-listen {read} covers --listen {w}: give it a port of its own"
        );
    }
    // One process per directory: the shard and batch locks are per process.
    std::fs::create_dir_all(&opts.data)
        .with_context(|| format!("creating {}", opts.data.display()))?;
    let lock_path = opts.data.join("LOCK");
    let lock = std::fs::File::create(&lock_path)
        .with_context(|| format!("creating {}", lock_path.display()))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => anyhow::bail!(
            "{} is in use by another wasp process (it holds {})",
            opts.data.display(),
            lock_path.display()
        ),
        Err(std::fs::TryLockError::Error(e)) => {
            return Err(e).with_context(|| format!("locking {}", lock_path.display()));
        }
    }
    // The address is tried before the batches mark the store unclean, so that a start that
    // cannot listen costs the next one no recount; it is let go meanwhile, so that a client
    // finds it refused, not hanging, while a recount runs.
    // Both are held at once, so that two addresses that collide with each other fail here too.
    let mut probes = Vec::new();
    for addr in std::iter::once(opts.listen).chain(opts.read_listen) {
        probes.push(
            tokio::net::TcpListener::bind(addr)
                .await
                .with_context(|| format!("listening on {addr}"))?,
        );
    }
    drop(probes);
    let store = Arc::new(Store::open(&opts.data, opts.sync).context("opening the chunk store")?);
    let chain = Chain {
        block_secs: opts.block_secs,
        price: opts.price,
        minimum_validity_blocks: opts.minimum_validity_blocks,
        usable_after_secs: opts.usable_after_secs,
    };
    let initial =
        (!opts.no_initial_batch).then_some((opts.initial_batch_depth, opts.initial_batch_days));
    let batches = {
        let (data, store) = (opts.data.clone(), store.clone());
        tokio::task::spawn_blocking(move || Batches::open(&data, chain, &store, initial)).await??
    };
    let listener = tokio::net::TcpListener::bind(opts.listen)
        .await
        .with_context(|| format!("listening on {}", opts.listen))?;
    let read_listener = match opts.read_listen {
        Some(addr) => Some(
            tokio::net::TcpListener::bind(addr)
                .await
                .with_context(|| format!("listening on {addr}"))?,
        ),
        None => None,
    };
    let seed = opts.seed.unwrap_or_else(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos() as u64)
    });
    let app = Arc::new(App {
        store,
        batches,
        chaos: Chaos {
            state: AtomicU64::new(seed),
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
    if let Some(r) = &read_listener {
        tracing::info!("wasp serving reads only on http://{}", r.local_addr()?);
    }
    tracing::info!(
        "wasp listening on http://{} (writes {}; data {}, chain {}, delay {:?} ms, error rate {})",
        listener.local_addr()?,
        if app.write_token.is_some() {
            "with the token"
        } else {
            "open"
        },
        opts.data.display(),
        opts.chain_id,
        opts.delay_ms,
        opts.error_rate
    );
    // After the signal, writes are refused (503), and the counts are saved once the writes in
    // flight have ended: requests that can stamp and writes whose client went away (they still
    // run). Reads are not waited for: they change no count, and a client of the read listener
    // must not decide whether a stop is clean. Whatever write has not ended a minute after the
    // signal makes Wasp exit with status 1, leaving the store unclean: the next start counts
    // the stamps again.
    let writes = axum::serve(listener, router(app.clone(), false));
    let reads = async {
        match read_listener {
            Some(l) => axum::serve(l, router(app.clone(), true)).await,
            None => std::future::pending().await,
        }
    };
    let serve = async { tokio::try_join!(writes.into_future(), reads).map(|_| ()) };
    let first = signal();
    let drained = async {
        first.await;
        app.stopping.store(true, Ordering::SeqCst);
        tracing::info!("stopping: refusing new writes, waiting for those in flight");
        let ended = async {
            while app.writes.load(Ordering::SeqCst) > 0 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        // A second signal does not wait out the minute.
        tokio::select! {
            () = ended => None,
            () = tokio::time::sleep(Duration::from_secs(60)) => Some("a minute after the signal"),
            () = signal() => Some("at a second signal"),
        }
    };
    let unclean = tokio::select! {
        r = serve => {
            r?;
            anyhow::bail!("the server stopped by itself");
        }
        unclean = drained => unclean,
    };
    if let Some(when) = unclean {
        tracing::warn!(
            "{} writes still running {when}: exiting with status 1 without saving the counts; \
             the next start counts them from the store",
            app.writes.load(Ordering::SeqCst)
        );
        // Returning would wait for the writes: the runtime joins its blocking tasks.
        std::process::exit(1);
    }
    let saved = app.clone();
    tokio::task::spawn_blocking(move || saved.batches.save(true)).await??;
    tracing::info!("wasp stopped; batch counts saved");
    drop(lock);
    Ok(())
}

async fn shutdown() {
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .expect("installing the SIGTERM handler");
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
    }
}

/// The API on one listener; `read_only` serves the reads alone (any other method on their
/// paths is `405`, and a write path is `404`).
fn router(app: Shared, read_only: bool) -> Router {
    let max_body = app.max_body;
    let reads = Router::new()
        .route("/", get(home::home))
        .route("/health", get(health))
        .route("/readiness", get(readiness))
        .route("/node", get(node))
        .route("/status", get(node_status))
        .route("/wallet", get(wallet))
        .route("/chainstate", get(chain_state))
        .route("/stamps", get(stamps))
        .route("/stamps/{id}", get(stamp))
        .route("/stamps/{id}/buckets", get(stamp_buckets))
        .route("/chunks/{address}", get(get_chunk))
        .route("/soc/{owner}/{id}", get(get_soc))
        .route("/bytes/{address}", get(get_bytes))
        .route("/bzz/{address}", get(bzz_root))
        .route("/bzz/{address}/", get(bzz_index))
        .route("/bzz/{address}/{*path}", get(bzz_path));
    if read_only {
        return reads
            .fallback(unknown)
            .layer(middleware::from_fn_with_state(app.clone(), chaos))
            .with_state(app);
    }
    // The write listener serves the reads too, so that the two cannot drift apart.
    reads
        .route("/stamps/{id}/{depth}", post(buy))
        .route("/stamps/dilute/{id}/{depth}", patch(dilute))
        .route("/chunks", post(post_chunk))
        .route("/soc/{owner}/{id}", post(post_soc))
        .route("/bytes", post(post_bytes))
        .fallback(unknown)
        .layer(DefaultBodyLimit::max(max_body))
        .layer(middleware::from_fn_with_state(app.clone(), guard_writes))
        .layer(middleware::from_fn_with_state(app.clone(), chaos))
        .with_state(app)
}

/// Every request but a GET or HEAD needs the write token (when one is set) and the free-space
/// floor.
async fn guard_writes(State(app): State<Shared>, req: Request, next: Next) -> Response {
    if req.method() == Method::GET || req.method() == Method::HEAD {
        return next.run(req).await;
    }
    // Refused early, without counting, so that retries during a stop do not hold it; the
    // handlers' `Writing::start` closes the race.
    if app.stopping.load(Ordering::SeqCst) {
        return stopping().into_response();
    }
    if let Some(token) = &app.write_token {
        let sent = req
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().split_once(char::is_whitespace))
            .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
            .map(|(_, credentials)| credentials.trim());
        if !sent.is_some_and(|sent| constant_time_eq(sent.as_bytes(), token.as_bytes())) {
            return status(StatusCode::UNAUTHORIZED).into_response();
        }
    }
    let disk = app.clone();
    let space = tokio::task::spawn_blocking(move || disk.disk.space())
        .await
        .unwrap_or_else(|e| {
            tracing::error!("checking the free disk space: {e}");
            Space::Unknown
        });
    match space {
        Space::Enough => {}
        Space::Low => {
            return ApiError::new(
                StatusCode::INSUFFICIENT_STORAGE,
                format!(
                    "wasp: less than {}% of the disk is free",
                    app.disk.min_free_percent
                ),
            )
            .into_response();
        }
        Space::Unknown => {
            return ApiError::new(
                StatusCode::INSUFFICIENT_STORAGE,
                "wasp: cannot read the free disk space",
            )
            .into_response();
        }
    }
    next.run(req).await
}

/// Compares the digests, so that neither the content nor the length of the token shows in the time.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let (a, b) = (
        alloy::primitives::keccak256(a),
        alloy::primitives::keccak256(b),
    );
    a.iter()
        .zip(b.iter())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

async fn chaos(State(app): State<Shared>, req: Request, next: Next) -> Response {
    let (delay, fail) = app.chaos.draw();
    if !delay.is_zero() {
        tokio::time::sleep(delay).await;
    }
    // A purchase is never failed: a 500 to one is "maybe bought" to the rolling manager, which
    // then holds the next purchase back for hours over a batch Wasp never made (issue 177).
    // It is delayed like every request.
    if fail && !is_purchase(&req) {
        tracing::debug!("injected failure: {} {}", req.method(), req.uri());
        return ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "wasp: injected failure")
            .into_response();
    }
    next.run(req).await
}

/// `POST /stamps/{amount}/{depth}`.
fn is_purchase(req: &Request) -> bool {
    req.method() == Method::POST
        && req
            .uri()
            .path()
            .strip_prefix("/stamps/")
            .is_some_and(|rest| rest.split('/').count() == 2)
}

async fn unknown(method: Method, uri: Uri) -> ApiError {
    tracing::warn!("not served by wasp: {method} {uri}");
    status(StatusCode::NOT_FOUND)
}

/// A 32-byte hex value in a path, with or without `0x`.
fn hex32(s: &str) -> Result<B256, ApiError> {
    let bytes = hex::decode(s.strip_prefix("0x").unwrap_or(s))
        .ok()
        .filter(|b| b.len() == 32)
        .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "invalid path params"))?;
    Ok(B256::from_slice(&bytes))
}

/// The batch an upload names (`Swarm-Postage-Batch-Id`), as its slot.
fn upload_batch(app: &App, headers: &HeaderMap) -> Result<u16, ApiError> {
    let Some(value) = headers.get("swarm-postage-batch-id") else {
        if headers.contains_key("swarm-postage-stamp") {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "wasp: pre-signed stamps (Swarm-Postage-Stamp) are not supported",
            ));
        }
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "Either 'Swarm-Postage-Stamp' or 'Swarm-Postage-Batch-Id' header must be set in the request",
        ));
    };
    let id = value
        .to_str()
        .ok()
        .and_then(|s| hex::decode(s.strip_prefix("0x").unwrap_or(s)).ok())
        .filter(|b| b.len() == 32)
        .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "invalid header params"))?;
    app.batches.for_upload(&B256::from_slice(&id))
}

fn reference(address: B256) -> Response {
    (
        StatusCode::CREATED,
        Json(json!({"reference": hex::encode(address)})),
    )
        .into_response()
}

/// Stores one chunk, stamping it with the batch in `slot`. A SOC replaces what is stored under
/// its address; a content-addressed chunk keeps it, unless the stored bytes no longer hash to
/// the address, or are malformed where the new ones are not ([`replaces`]).
async fn put(
    app: &Shared,
    address: B256,
    slot: u16,
    chunk: Vec<u8>,
    soc: bool,
) -> Result<(), ApiError> {
    let app = app.clone();
    let writing = Writing::start(&app)?;
    tokio::task::spawn_blocking(move || {
        let _writing = writing;
        let stamp = || app.batches.stamp(slot, bucket(&address));
        let unstamp = || app.batches.unstamp(slot, bucket(&address));
        if soc {
            app.store.put(&address, slot, &chunk, stamp, unstamp)
        } else {
            app.store
                .put_content(&address, slot, &chunk, replaces(&address), stamp, unstamp)
        }
        .map(|_| ())
    })
    .await
    .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
}

/// Whether new bytes for a stored content-addressed chunk replace the stored ones (the new ones
/// hash to `address`): when the stored bytes no longer do (damaged on disk), or when the stored
/// chunk is a plain chunk whose span and payload disagree (which readers refuse) and the new one
/// a plain chunk whose agree. A chunk whose span has its top byte set (a redundancy level, or
/// encrypted noise) is never replaced by the length rule.
fn replaces(address: &B256) -> impl FnOnce(&[u8], &[u8]) -> bool + '_ {
    move |stored, new| {
        let hashes = (SPAN..=SPAN + CHUNK_SIZE).contains(&stored.len())
            && cac_address(
                u64::from_le_bytes(stored[..SPAN].try_into().unwrap()),
                &stored[SPAN..],
            ) == *address;
        !hashes
            || (plain_well_formed(stored) == Some(false) && plain_well_formed(new) == Some(true))
    }
}

/// Whether a chunk `span ‖ payload` has the payload its span states, if it is a plain chunk
/// (span below 2^56: no redundancy level in its top byte, nor encrypted noise).
pub(crate) fn plain_well_formed(wire: &[u8]) -> Option<bool> {
    let span = u64::from_le_bytes(wire.get(..SPAN)?.try_into().ok()?);
    let payload = wire.len() - SPAN;
    if span >> 56 != 0 {
        return None;
    }
    Some(if span <= CHUNK_SIZE as u64 {
        payload as u64 == span
    } else {
        payload == 32 * crate::swarm::file::child_count(span)
    })
}

async fn read(app: &Shared, address: B256) -> Result<Option<Vec<u8>>, ApiError> {
    let app = app.clone();
    tokio::task::spawn_blocking(move || app.store.get(&address))
        .await
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(ApiError::from)
}

fn octets(body: Vec<u8>) -> Response {
    (
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/octet-stream"),
        )],
        body,
    )
        .into_response()
}

async fn health() -> Json<Value> {
    Json(json!({"status": "ok", "version": BEE_VERSION, "apiVersion": API_VERSION}))
}

/// Not ready once a stop has begun, on either listener: writes are refused, and reads end
/// with the process moments later.
async fn readiness(State(app): State<Shared>) -> Response {
    if app.stopping.load(Ordering::SeqCst) {
        return stopping().into_response();
    }
    Json(json!({"code": 200, "message": "OK"})).into_response()
}

async fn node() -> Json<Value> {
    Json(json!({"beeMode": "full", "chequebookEnabled": false, "swapEnabled": false}))
}

async fn node_status(State(app): State<Shared>) -> Json<Value> {
    Json(json!({
        "overlay": hex::encode(B256::ZERO),
        "proximity": 0,
        "beeMode": "full",
        "reserveSize": 0,
        "reserveSizeWithinRadius": 0,
        "pullsyncRate": 0,
        "storageRadius": 0,
        "connectedPeers": 0,
        "neighborhoodSize": 0,
        "batchCommitment": 0,
        "isReachable": true,
        "lastSyncedBlock": app.batches.block(),
        "committedDepth": 0,
        "isWarmingUp": false,
    }))
}

async fn wallet(State(app): State<Shared>) -> Json<Value> {
    Json(json!({
        "bzzBalance": "100000000000000000000",
        "nativeTokenBalance": "1000000000000000000000",
        "chainID": app.chain_id,
        "chequebookContractAddress": Address::ZERO,
        "walletAddress": Address::ZERO,
    }))
}

async fn chain_state(State(app): State<Shared>) -> Json<Value> {
    Json(app.batches.chain_state())
}

async fn stamps(State(app): State<Shared>) -> Json<Value> {
    Json(app.batches.list())
}

async fn stamp(State(app): State<Shared>, Path(id): Path<String>) -> Result<Json<Value>, ApiError> {
    Ok(Json(app.batches.get(&hex32(&id)?)?))
}

async fn stamp_buckets(
    State(app): State<Shared>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let id = hex32(&id)?;
    let answer = tokio::task::spawn_blocking(move || app.batches.buckets(&id))
        .await
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
    Ok(Json(answer))
}

#[derive(serde::Deserialize)]
struct BuyQuery {
    label: Option<String>,
}

/// `POST /stamps/{amount}/{depth}`, with the `immutable` header (Bee 2.8.3's default: true).
async fn buy(
    State(app): State<Shared>,
    Path((amount, depth)): Path<(String, String)>,
    Query(q): Query<BuyQuery>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let invalid = || ApiError::new(StatusCode::BAD_REQUEST, "invalid path params");
    let amount: u128 = amount.parse().map_err(|_| invalid())?;
    let depth: u8 = depth.parse().map_err(|_| invalid())?;
    let immutable = match headers.get("immutable").map(|v| v.to_str().unwrap_or("")) {
        None => true,
        Some(v) if v.eq_ignore_ascii_case("true") => true,
        Some(v) if v.eq_ignore_ascii_case("false") => false,
        Some(_) => {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "invalid header params",
            ));
        }
    };
    let label = q.label.unwrap_or_default();
    let app2 = app.clone();
    let writing = Writing::start(&app)?;
    let id = tokio::task::spawn_blocking(move || {
        let _writing = writing;
        app2.batches.buy(amount, depth, immutable, &label)
    })
    .await
    .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
    tracing::info!(
        "bought batch {} (depth {depth}, amount {amount}, immutable {immutable})",
        hex::encode(id)
    );
    Ok((
        StatusCode::CREATED,
        Json(json!({"batchID": hex::encode(id), "txHash": format!("0x{}", hex::encode(id))})),
    )
        .into_response())
}

/// `PATCH /stamps/dilute/{id}/{depth}`: Bee's dilution, free like a purchase.
async fn dilute(
    State(app): State<Shared>,
    Path((id, depth)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let id = hex32(&id)?;
    let depth: u8 = depth
        .parse()
        .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "invalid path params"))?;
    let app2 = app.clone();
    let writing = Writing::start(&app)?;
    tokio::task::spawn_blocking(move || {
        let _writing = writing;
        app2.batches.dilute(&id, depth)
    })
    .await
    .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
    tracing::info!("diluted batch {} to depth {depth}", hex::encode(id));
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({"batchID": hex::encode(id), "txHash": format!("0x{}", hex::encode(id))})),
    )
        .into_response())
}

/// The address of a SOC in wire form whose signature recovers to its owner.
fn soc_wire_address(wire: &[u8]) -> Option<B256> {
    if wire.len() < SOC_HEADER + SPAN || wire.len() > SOC_HEADER + SPAN + CHUNK_SIZE {
        return None;
    }
    let id = B256::from_slice(&wire[..32]);
    let sig = Signature::from_raw(&wire[32..SOC_HEADER]).ok()?;
    let span = u64::from_le_bytes(wire[SOC_HEADER..SOC_HEADER + SPAN].try_into().unwrap());
    let cac = cac_address(span, &wire[SOC_HEADER + SPAN..]);
    let owner = sig
        .recover_address_from_msg(signing_digest(&id, &cac).as_slice())
        .ok()?;
    Some(soc_address(&id, &owner))
}

/// `POST /chunks`: a content-addressed chunk `span ‖ payload`; like Bee, a body too long for
/// one is taken as a SOC in wire form.
async fn post_chunk(
    State(app): State<Shared>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let slot = upload_batch(&app, &headers)?;
    if body.len() < SPAN {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "insufficient data length",
        ));
    }
    let soc = body.len() > SPAN + CHUNK_SIZE;
    let address = if !soc {
        let span = u64::from_le_bytes(body[..SPAN].try_into().unwrap());
        cac_address(span, &body[SPAN..])
    } else {
        soc_wire_address(&body)
            .ok_or_else(|| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "create chunk error"))?
    };
    put(&app, address, slot, body.to_vec(), soc).await?;
    Ok(reference(address))
}

async fn get_chunk(
    State(app): State<Shared>,
    Path(address): Path<String>,
) -> Result<Response, ApiError> {
    let address = hex32(&address)?;
    match read(&app, address).await? {
        Some(chunk) => Ok(octets(chunk)),
        None => Err(ApiError::new(StatusCode::NOT_FOUND, "chunk not found")),
    }
}

#[derive(serde::Deserialize)]
struct SocQuery {
    sig: Option<String>,
}

fn owner_and_id(owner: &str, id: &str) -> Result<(Address, B256), ApiError> {
    let owner: Address = owner
        .parse()
        .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "invalid path params"))?;
    Ok((owner, hex32(id)?))
}

/// `POST /soc/{owner}/{id}?sig=…` with `span ‖ payload`.
async fn post_soc(
    State(app): State<Shared>,
    Path((owner, id)): Path<(String, String)>,
    Query(q): Query<SocQuery>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (owner, id) = owner_and_id(&owner, &id)?;
    let sig = q
        .sig
        .as_deref()
        .and_then(|s| hex::decode(s.strip_prefix("0x").unwrap_or(s)).ok())
        .filter(|s| s.len() == 65)
        .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "invalid query params"))?;
    let slot = upload_batch(&app, &headers)?;
    if body.len() < SPAN {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "short chunk data"));
    }
    if body.len() > SPAN + CHUNK_SIZE {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "payload too large",
        ));
    }
    let span = u64::from_le_bytes(body[..SPAN].try_into().unwrap());
    let cac = cac_address(span, &body[SPAN..]);
    let signer = Signature::from_raw(&sig)
        .map_err(|_| ApiError::new(StatusCode::UNAUTHORIZED, "invalid address"))?
        .recover_address_from_msg(signing_digest(&id, &cac).as_slice())
        .ok();
    if signer != Some(owner) {
        return Err(ApiError::new(StatusCode::UNAUTHORIZED, "invalid chunk"));
    }
    let address = soc_address(&id, &owner);
    let mut wire = Vec::with_capacity(SOC_HEADER + body.len());
    wire.extend_from_slice(id.as_slice());
    wire.extend_from_slice(&sig);
    wire.extend_from_slice(&body);
    put(&app, address, slot, wire, true).await?;
    Ok(reference(address))
}

/// `GET /soc/{owner}/{id}`: the payload, with the signature in `Swarm-Soc-Signature`.
async fn get_soc(
    State(app): State<Shared>,
    Path((owner, id)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let (owner, id) = owner_and_id(&owner, &id)?;
    let wire = read(&app, soc_address(&id, &owner))
        .await?
        .filter(|w| w.len() >= SOC_HEADER + SPAN)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "chunk not found"))?;
    let mut resp = octets(wire[SOC_HEADER + SPAN..].to_vec());
    resp.headers_mut().insert(
        "swarm-soc-signature",
        HeaderValue::from_str(&hex::encode(&wire[32..SOC_HEADER])).unwrap(),
    );
    Ok(resp)
}

/// `POST /bytes`: the data as a chunk tree without erasure coding or encryption, whatever
/// `Swarm-Redundancy-Level` says (the reference is the one `ethswarm_verify::file` computes).
async fn post_bytes(
    State(app): State<Shared>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let slot = upload_batch(&app, &headers)?;
    if headers
        .get("swarm-encrypt")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("true"))
    {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "wasp: encrypted uploads are not supported",
        ));
    }
    let app2 = app.clone();
    let writing = Writing::start(&app)?;
    let root = tokio::task::spawn_blocking(move || {
        let _writing = writing;
        file_tree(&body, &mut |address, span, payload| {
            app2.store
                .put_content(
                    &address,
                    slot,
                    &chunk_wire(span, payload),
                    replaces(&address),
                    || app2.batches.stamp(slot, bucket(&address)),
                    || app2.batches.unstamp(slot, bucket(&address)),
                )
                .map(|_| ())
                .map_err(anyhow::Error::from)
        })
    })
    .await
    .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| match e.downcast::<ApiError>() {
        Ok(api) => api,
        Err(e) => ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
    })?;
    Ok(reference(root))
}

/// The store as a source of chunks for [`read_leaves`].
#[derive(Clone)]
struct StoreSource(Arc<Store>);

impl ChunkSource for StoreSource {
    async fn chunk(&self, address: B256) -> Result<Vec<u8>> {
        let store = self.0.clone();
        tokio::task::spawn_blocking(move || store.get(&address))
            .await??
            .ok_or_else(|| crate::swarm::bzz::Missing(address).into())
    }
}

/// Whether an error is the store's own (an I/O error, or a read that panicked): a `500`.
fn store_fault(e: &anyhow::Error) -> bool {
    e.chain()
        .any(|c| c.is::<std::io::Error>() || c.is::<tokio::task::JoinError>())
}

impl crate::swarm::bzz::ChunkProbe for StoreSource {
    async fn chunk_if_any(&self, address: B256) -> Result<Option<Vec<u8>>> {
        let store = self.0.clone();
        Ok(tokio::task::spawn_blocking(move || store.get(&address)).await??)
    }
}

async fn get_bytes(
    State(app): State<Shared>,
    Path(address): Path<String>,
) -> Result<Response, ApiError> {
    let root = hex32(&address)?;
    let Some(root_chunk) = read(&app, root).await? else {
        return Err(status(StatusCode::NOT_FOUND));
    };
    // An erasure-coded file (one bzz-copy brought from Bee's `/bzz`) is read from its data
    // chunks, as `/bzz` reads it; a plain one through `read_leaves`, several leaves at a time.
    if crate::swarm::bzz::is_coded(&root_chunk) {
        let src = StoreSource(app.store.clone());
        let data = crate::swarm::bzz::read_file(&src, root, app.max_body as u64)
            .await
            .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
        let mut resp = octets(data);
        resp.headers_mut().insert(
            header::ETAG,
            HeaderValue::from_str(&format!("\"{}\"", hex::encode(root))).unwrap(),
        );
        return Ok(resp);
    }
    let mut data = Vec::new();
    read_leaves(
        &StoreSource(app.store.clone()),
        root,
        app.max_body as u64,
        8,
        &mut |leaf| {
            data.extend_from_slice(&leaf);
            Ok(())
        },
    )
    .await
    .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
    let mut resp = octets(data);
    resp.headers_mut().insert(
        header::ETAG,
        HeaderValue::from_str(&format!("\"{}\"", hex::encode(root))).unwrap(),
    );
    Ok(resp)
}

/// `GET /bzz/{address}`: like Bee, a redirect to `/bzz/{address}/`, so that the page's
/// relative links resolve below its reference. The location is relative (`{address}/`): it
/// stays right behind a proxy that serves Wasp below a path prefix.
async fn bzz_root(
    Path(address): Path<String>,
    axum::extract::RawQuery(query): axum::extract::RawQuery,
) -> Result<Response, ApiError> {
    hex32(&address)?;
    let query = query.as_deref().map_or(String::new(), |q| format!("?{q}"));
    Ok((
        StatusCode::PERMANENT_REDIRECT,
        [(
            header::LOCATION,
            HeaderValue::from_str(&format!("{address}/{query}"))
                .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "invalid path params"))?,
        )],
    )
        .into_response())
}

async fn bzz_index(
    State(app): State<Shared>,
    Path(address): Path<String>,
) -> Result<Response, ApiError> {
    bzz(app, address, String::new(), None).await
}

async fn bzz_path(
    State(app): State<Shared>,
    Path((address, path)): Path<(String, String)>,
    axum::extract::RawQuery(query): axum::extract::RawQuery,
) -> Result<Response, ApiError> {
    bzz(app, address, path, query).await
}

/// A path segment for a relative `Location`: percent-encoded but for RFC 3986's unreserved
/// characters and sub-delimiters, after `./` so that a `:` in it is never read as a scheme.
fn relative_segment(segment: &str) -> String {
    let mut out = String::from("./");
    for b in segment.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=@".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Bee's answer for a path a manifest does not hold.
fn not_in_manifest() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, "address not found or incorrect")
}

/// A website manifest to serve files from.
struct Site {
    root: B256,
    src: crate::swarm::bzz::WithChunk<StoreSource>,
    meta: std::collections::BTreeMap<String, String>,
    /// The update's index and version (`v1`, `v2`), when it came from a feed.
    feed: Option<(u64, &'static str)>,
}

/// The site of the manifest `root`: itself, or the content of the newest update when it is a
/// feed manifest; `None` for a feed without updates.
async fn resolve_site(store: &StoreSource, root: B256) -> Result<Option<Site>> {
    use crate::swarm::bzz::{Feed, WithChunk, root_metadata, wrapped};
    let mut site = Site {
        root,
        src: WithChunk {
            inner: store.clone(),
            extra: None,
        },
        meta: root_metadata(store, root).await?,
        feed: None,
    };
    if let Some(feed) = Feed::from_metadata(&site.meta)? {
        let Some((index, wire)) = feed.latest(store, None).await? else {
            return Ok(None);
        };
        let w = wrapped(&feed, index, &wire)?;
        site.root = w.address;
        site.src.extra = w.chunk.map(|c| (w.address, Arc::new(c)));
        site.meta = root_metadata(&site.src, site.root).await?;
        site.feed = Some((index, w.version));
    }
    Ok(Some(site))
}

/// `GET /bzz/{address}/{path}`: the file at `path` in the Mantaray manifest `address`, as Bee
/// serves it. A feed manifest is first resolved to its newest update's content
/// (`Swarm-Feed-Index`, `Swarm-Feed-Resolved-Version`). An empty path is the manifest's
/// `website-index-document`; a path that is not a file is tried as a directory holding it
/// (`path/index.html`; asked for without its slash, a redirect to `path/`), then the
/// `website-error-document` is served, with `200` as Bee does.
async fn bzz(
    app: Shared,
    address: String,
    path: String,
    query: Option<String>,
) -> Result<Response, ApiError> {
    use crate::swarm::bzz;
    let root = hex32(&address)?;
    let store = StoreSource(app.store.clone());
    // A store error is a 500, as on `GET /bytes`. A manifest that cannot be read is Bee's
    // 404: logged as a warning for a chunk missing below a stored root (a copy that stopped
    // halfway), at debug for anything else (a reference that is no manifest: the client's).
    // The path is the client's, decoded: logged escaped (`{:?}`), on one line.
    let fail = |e: anyhow::Error| {
        if store_fault(&e) {
            tracing::warn!("bzz {address}/{path:?}: {e:#}");
            return ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "wasp: store error");
        }
        if bzz::is_missing(&e) {
            tracing::warn!("bzz {address}/{path:?}: {e:#}");
        } else {
            tracing::debug!("bzz {address}/{path:?}: {e:#}");
        }
        not_in_manifest()
    };
    if read(&app, root).await?.is_none() {
        return Err(not_in_manifest());
    }
    let Some(Site {
        root,
        src,
        meta,
        feed: feed_headers,
    }) = resolve_site(&store, root).await.map_err(fail)?
    else {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "feed not found"));
    };
    let index_doc = meta.get("website-index-document").cloned();
    let error_doc = meta.get("website-error-document").cloned();
    let mut candidates = Vec::new();
    match (&index_doc, path.is_empty()) {
        (Some(doc), true) => candidates.push(doc.clone()),
        (None, true) => {}
        (doc, false) => {
            candidates.push(path.clone());
            if let Some(doc) = doc {
                candidates.push(format!("{}/{doc}", path.trim_end_matches('/')));
            }
        }
    }
    let mut found = None;
    for (k, c) in candidates.iter().enumerate() {
        if let Some(f) = bzz::lookup_file(&src, root, c.as_bytes())
            .await
            .map_err(fail)?
        {
            // A directory asked for without its slash: like Bee, a redirect to it with the
            // slash, so that the page's relative links resolve inside it (relative, as in
            // `bzz_root`).
            if k == 1 && !path.ends_with('/') {
                let last = path.rsplit('/').next().unwrap_or_default();
                let query = query.as_deref().map_or(String::new(), |q| format!("?{q}"));
                let location = format!("{}/{query}", relative_segment(last));
                return Ok((
                    StatusCode::PERMANENT_REDIRECT,
                    [(
                        header::LOCATION,
                        HeaderValue::from_str(&location).map_err(|_| not_in_manifest())?,
                    )],
                )
                    .into_response());
            }
            found = Some((f, c.clone()));
            break;
        }
    }
    // The error document stands in for a path that is not there; an empty path is the index
    // document or a 404 (both as Bee 2.8.3 does, checked on bee-factory, 2026-12-15).
    if found.is_none()
        && !path.is_empty()
        && let Some(doc) = &error_doc
        && let Some(f) = bzz::lookup_file(&src, root, doc.as_bytes())
            .await
            .map_err(fail)?
    {
        // Served with 200, as Bee does.
        found = Some((f, doc.clone()));
    }
    let Some(((file, file_meta), served)) = found else {
        return Err(not_in_manifest());
    };
    let data = bzz::read_file(&src, file, app.max_body as u64)
        .await
        .map_err(|e| {
            tracing::warn!("bzz {address}/{path:?}: file {file}: {e:#}");
            if store_fault(&e) {
                ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "wasp: store error")
            } else {
                ApiError::new(StatusCode::NOT_FOUND, "wasp: file unreadable")
            }
        })?;
    let filename = file_meta
        .get("Filename")
        .cloned()
        .unwrap_or_else(|| served.rsplit('/').next().unwrap_or_default().to_owned());
    let content_type = file_meta
        .get("Content-Type")
        .cloned()
        .unwrap_or_else(|| guess_type(&filename).to_owned());
    let mut resp = data.into_response();
    let h = resp.headers_mut();
    let value = |s: &str| HeaderValue::from_str(s).ok();
    // A manifest's Content-Type that is no valid header value: the name's type instead.
    if let Some(v) = value(&content_type).or_else(|| value(guess_type(&filename))) {
        h.insert(header::CONTENT_TYPE, v);
    }
    if let Some(v) = value(&format!(
        "inline; filename=\"{}\"",
        filename.replace(['"', '\\'], "_")
    )) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    h.insert(
        header::ETAG,
        HeaderValue::from_str(&format!("\"{}\"", hex::encode(file))).unwrap(),
    );
    if let Some((index, version)) = feed_headers {
        h.insert(
            "swarm-feed-index",
            HeaderValue::from_str(&format!("{index:016x}")).unwrap(),
        );
        h.insert(
            "swarm-feed-resolved-version",
            HeaderValue::from_static(version),
        );
        // As Bee sends it: a CORS front (wasp-cors, Caddy) adds the Allow-Origin.
        h.insert(
            header::ACCESS_CONTROL_EXPOSE_HEADERS,
            HeaderValue::from_static("Swarm-Feed-Index, Swarm-Feed-Resolved-Version"),
        );
    }
    Ok(resp)
}

/// A content type from a file name's extension, for a manifest entry that names none.
fn guess_type(name: &str) -> &'static str {
    let ext = name
        .rsplit_once('.')
        .map_or("", |(_, e)| e)
        .to_ascii_lowercase();
    match ext.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json",
        "wasm" => "application/wasm",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "txt" => "text/plain; charset=utf-8",
        "woff2" => "font/woff2",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
pub(crate) mod tests;
