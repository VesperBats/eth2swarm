//! Building a closed period's proof entries from a beacon node (`docs/blocks1.md`,
//! "Publishing", step 6).
//!
//! The beacon blocks are untrusted input and are checked before anything is built from them:
//! the period's block roots, rebuilt from the blocks, must hash to the period's
//! `block_summary_root` (from `historical_summaries` of the finalized state; the follower
//! takes it from `--beacon`, which blocks1 trusts for that root for now), and every
//! block the dataset holds must be the execution block its beacon block names.

use std::collections::BTreeMap;
use std::future::Future;

use alloy::primitives::B256;
use anyhow::{Context, Result, ensure};
use futures::{StreamExt, TryStreamExt, stream};
use reqwest::{StatusCode, Url};

use super::beacon::{BeaconEras, Entry, Fork, SLOTS_PER_PERIOD, VectorTree};
use super::ssz::{HashedBlock, hash_signed_block, state_summaries};
use crate::swarm::bee::{ReadError, read_capped, shown_url};

/// The most bytes read for one block: above the 10 MiB a block may have on the wire. The node
/// is untrusted, so no body is read whole.
const BLOCK_MAX: usize = 16 << 20;

/// The most bytes read for a finalized header or a sync status (a few hundred bytes each).
const SMALL_MAX: usize = 64 << 10;

/// How far back before a period a beacon block is looked for, when the period's first slots
/// are missed.
const LOOK_BACK: u64 = 64;

/// The beacon blocks of a chain, by slot.
pub trait BeaconSource {
    /// The block of `slot`, hashed; `None` for a missed slot.
    fn block(&self, slot: u64) -> impl Future<Output = Result<Option<HashedBlock>>> + Send;
}

/// A beacon node's REST API (`/eth/v2/beacon/blocks/<slot>`, SSZ).
pub struct BeaconBlocks {
    base: Url,
    http: reqwest::Client,
    spec: BeaconEras,
}

impl BeaconBlocks {
    /// See [`BeaconEras::stop_before`].
    pub fn stop_before(&mut self, slot: u64) {
        self.spec.stop_before(slot);
    }

    pub fn new(mut base: Url, spec: BeaconEras) -> Result<Self> {
        // `join` keeps no query nor fragment: a key passed in one would be lost on every
        // request.
        ensure!(
            base.query().is_none() && base.fragment().is_none(),
            "a beacon node URL with a query or a fragment ({} and more): pass a key another way",
            shown_url(&base)
        );
        // `join` replaces the last path segment of a base without a trailing slash.
        if !base.path().ends_with('/') {
            base.set_path(&format!("{}/", base.path()));
        }
        Ok(Self {
            base,
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(60))
                .build()?,
            spec,
        })
    }

    async fn fetch(&self, slot: u64) -> Result<Option<HashedBlock>> {
        let url = self.base.join(&format!("eth/v2/beacon/blocks/{slot}"))?;
        // reqwest's errors carry the URL, a key in it included: they go without it.
        let resp = self
            .http
            .get(url)
            .header("Accept", "application/octet-stream")
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;
        if resp.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let resp = resp
            .error_for_status()
            .map_err(reqwest::Error::without_url)?;
        // Refused before reading when announced; `read_capped` holds a body that is not.
        if let Some(n) = resp.content_length() {
            ensure!(
                n <= BLOCK_MAX as u64,
                "slot {slot}: a body of {n} bytes, above {BLOCK_MAX}"
            );
        }
        let fork = self
            .spec
            .fork_at(slot)
            .with_context(|| format!("slot {slot} before Bellatrix"))?;
        let header = |name: &str| {
            resp.headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_ascii_lowercase()
        };
        let (kind, version) = (header("content-type"), header("eth-consensus-version"));
        ensure!(
            kind.starts_with("application/octet-stream"),
            "the node answered {kind:?}, not SSZ"
        );
        ensure!(
            version == fork.name(),
            "the node says slot {slot} is {version:?}, this build has it in {}",
            fork.name()
        );
        let ssz = read_capped(resp, BLOCK_MAX)
            .await
            .map_err(ReadError::without_url)?;
        let h = hash_signed_block(fork, &ssz)?;
        ensure!(
            h.slot == slot,
            "asked for slot {slot}, got a block of slot {}",
            h.slot
        );
        Ok(Some(h))
    }
}

/// The largest beacon state read (mainnet's is about 340 MB at the end of 2026).
const STATE_MAX: usize = 1 << 30;

/// A finalized state blocks1 cannot read: of a fork it has no layout for or another than its
/// own table has, not SSZ, larger than [`STATE_MAX`], or refused with a 4xx that waiting does
/// not change (all but 404, 408, 425 and 429: no SSZ, no access, a malformed request). The
/// caller stops on it. A 404 may be a state not there yet, or a node without the debug API;
/// see [`not_found`].
#[derive(Debug)]
pub struct Unreadable(pub String);

impl std::fmt::Display for Unreadable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Unreadable {}

impl BeaconBlocks {
    /// The slot of the finalized block header (`/eth/v1/beacon/headers/finalized`): a small
    /// answer, asked before the state is.
    pub async fn finalized_slot(&self) -> Result<u64> {
        header_slot(&self.small_json("eth/v1/beacon/headers/finalized").await?)
    }

    /// A small JSON answer, read up to [`SMALL_MAX`] bytes.
    async fn small_json(&self, path: &str) -> Result<serde_json::Value> {
        let read = async {
            let resp = self
                .http
                .get(self.base.join(path)?)
                .send()
                .await
                .and_then(reqwest::Response::error_for_status)
                .map_err(reqwest::Error::without_url)?;
            let body = read_capped(resp, SMALL_MAX)
                .await
                .map_err(ReadError::without_url)?;
            serde_json::from_slice::<serde_json::Value>(&body).context("not JSON")
        };
        read.await.with_context(|| format!("GET {path}"))
    }

    /// Whether the node says it is synced (`/eth/v1/node/syncing`).
    pub async fn synced(&self) -> Result<bool> {
        let v = self.small_json("eth/v1/node/syncing").await?;
        v["data"]["is_syncing"]
            .as_bool()
            .map(|syncing| !syncing)
            .context("a sync status without is_syncing")
    }

    /// The slot and the `block_summary_root`s of the finalized state's `historical_summaries`,
    /// from its SSZ (`/eth/v2/debug/beacon/states/finalized`, which every client serves).
    pub async fn finalized_summaries(&self) -> Result<(u64, Vec<B256>)> {
        let url = self.base.join("eth/v2/debug/beacon/states/finalized")?;
        let resp = self
            .http
            .get(url)
            .header("Accept", "application/octet-stream")
            // A few hundred MB: more than a block's minute.
            .timeout(std::time::Duration::from_secs(900))
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;
        let status = resp.status();
        if status.is_client_error()
            && ![
                StatusCode::NOT_FOUND,
                StatusCode::REQUEST_TIMEOUT,
                StatusCode::TOO_EARLY,
                StatusCode::TOO_MANY_REQUESTS,
            ]
            .contains(&status)
        {
            return Err(Unreadable(format!("the node answered {status}")).into());
        }
        let resp = resp
            .error_for_status()
            .map_err(reqwest::Error::without_url)?;
        if let Some(n) = resp.content_length()
            && n > STATE_MAX as u64
        {
            return Err(Unreadable(format!("a state of {n} bytes, above {STATE_MAX}")).into());
        }
        let header = |name: &str| {
            resp.headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_ascii_lowercase()
        };
        let (kind, version) = (header("content-type"), header("eth-consensus-version"));
        if !kind.starts_with("application/octet-stream") {
            return Err(
                Unreadable(format!("the node answered its state as {kind:?}, not SSZ")).into(),
            );
        }
        const READ: [Fork; 4] = [Fork::Capella, Fork::Deneb, Fork::Electra, Fork::Fulu];
        // Gloas's state layout is not known to this build (`docs/blocks1.md`, open point 1).
        let unknown = |fork: &str| {
            Unreadable(format!(
                "a finalized state of fork {fork:?}, which blocks1 does not read yet"
            ))
        };
        // The fork the node names; a proxy that drops the header leaves it to the state's slot.
        let named = match version.as_str() {
            "" => None,
            v @ ("phase0" | "altair" | "bellatrix") => {
                return Err(Unreadable(format!(
                    "the node names its finalized state's fork {v:?}, before any fork blocks1 reads"
                ))
                .into());
            }
            v => Some(
                READ.into_iter()
                    .find(|f| f.name() == v)
                    .ok_or_else(|| unknown(v))?,
            ),
        };
        let ssz = read_capped(resp, STATE_MAX).await.map_err(|e| match e {
            ReadError::TooLarge(max) => Unreadable(format!("a state above {max} bytes")).into(),
            e => anyhow::Error::new(e.without_url()),
        })?;
        let fork = match named {
            Some(fork) => fork,
            None => {
                // BeaconState's slot, after genesis_time and genesis_validators_root.
                let slot = ssz
                    .get(40..48)
                    .map(|b| u64::from_le_bytes(b.try_into().expect("8 bytes")))
                    .ok_or_else(|| Unreadable(format!("a state of {} bytes", ssz.len())))?;
                match self.spec.fork_at(slot) {
                    Some(fork) if READ.contains(&fork) => fork,
                    Some(fork) if fork > Fork::Fulu => return Err(unknown(fork.name()).into()),
                    _ => {
                        return Err(Unreadable(format!(
                            "a state of slot {slot}, before any fork blocks1 reads"
                        ))
                        .into());
                    }
                }
            }
        };
        let (slot, roots) =
            state_summaries(fork, &ssz).map_err(|e| Unreadable(format!("{e:#}")))?;
        // Only a check when the node named the fork; one taken from the slot passes it.
        if self.spec.fork_at(slot) != Some(fork) {
            return Err(Unreadable(format!(
                "the node says its state of slot {slot} is {}, this build has it in {:?}",
                fork.name(),
                self.spec.fork_at(slot).map(Fork::name)
            ))
            .into());
        }
        Ok((slot, roots))
    }
}

/// Whether `e` is, or was caused by, an [`Unreadable`] state: the caller stops.
pub fn refused(e: &anyhow::Error) -> bool {
    e.chain().any(|c| c.is::<Unreadable>())
}

/// Whether `e` is a 404: at a period close a state not there yet, at start-up (when a synced
/// node has a finalized state) most likely a node without the debug API.
pub fn not_found(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        c.downcast_ref::<reqwest::Error>()
            .and_then(reqwest::Error::status)
            == Some(StatusCode::NOT_FOUND)
    })
}

/// The slot of a `/eth/v1/beacon/headers/<id>` answer, a decimal string (or a number).
fn header_slot(v: &serde_json::Value) -> Result<u64> {
    let slot = &v["data"]["header"]["message"]["slot"];
    slot.as_str()
        .and_then(|s| s.parse().ok())
        .or_else(|| slot.as_u64())
        .context("a finalized header without a slot")
}

/// Tries for each beacon block before a period is given up.
const ATTEMPTS: u32 = 6;

impl BeaconSource for BeaconBlocks {
    async fn block(&self, slot: u64) -> Result<Option<HashedBlock>> {
        let mut wait = std::time::Duration::from_secs(2);
        for attempt in 1.. {
            match self.fetch(slot).await {
                Ok(b) => return Ok(b),
                Err(e) if attempt < ATTEMPTS && transient(&e) => {
                    tracing::warn!("beacon block {slot}, attempt {attempt}/{ATTEMPTS}: {e:#}");
                    tokio::time::sleep(wait).await;
                    wait *= 2;
                }
                Err(e) => return Err(e.context(format!("beacon block {slot}"))),
            }
        }
        unreachable!()
    }
}

/// Whether a failed fetch may succeed when tried again: blocks1's one rule for beacon
/// requests ([`crate::lc1::source::HttpStatus::transient`], over the whole chain: a body cut
/// off mid-read is a reqwest error under `read_capped`'s). A block that fails a check (its
/// fork, content type, slot or SSZ) fails the same way every time.
fn transient(e: &anyhow::Error) -> bool {
    crate::lc1::source::HttpStatus::transient(e)
}

/// Beacon blocks fetched at once while a period is built.
const CONCURRENCY: usize = 16;

/// The entries of period `period`, one per slot, for the blocks the dataset holds (`held`:
/// number → hash, every block of the dataset in the period, all after the Merge), and the
/// first and last of them. Only for a period from Capella on, whose `block_summary_root` is in
/// `historical_summaries`: the entries verify under that anchor only.
pub async fn build(
    src: &impl BeaconSource,
    eras: &BeaconEras,
    period: u64,
    block_summary_root: &B256,
    held: &BTreeMap<u64, B256>,
) -> Result<(Vec<Option<Entry>>, (u64, u64))> {
    ensure!(
        !held.is_empty(),
        "period {period}: no block of the dataset in it"
    );
    ensure!(
        period >= eras.capella_period,
        "period {period} is before Capella (period {}): no historical summary holds it",
        eras.capella_period
    );
    let first_slot = period * SLOTS_PER_PERIOD;
    let fetched: Vec<Option<HashedBlock>> = stream::iter(first_slot..first_slot + SLOTS_PER_PERIOD)
        .map(|slot| src.block(slot))
        .buffered(CONCURRENCY)
        .try_collect()
        .await?;
    // A node without the period (pruned, still backfilling, a wrong URL) answers every slot
    // as missed: said before the look-back below takes it for missed slots on chain.
    ensure!(
        fetched.iter().any(Option::is_some),
        "period {period}: the beacon node has no block of it (pruned, not backfilled, or a \
         wrong URL?)"
    );
    let mut roots = Vec::with_capacity(SLOTS_PER_PERIOD as usize);
    let mut blocks: Vec<Option<HashedBlock>> = Vec::with_capacity(SLOTS_PER_PERIOD as usize);
    // `block_roots[i]` is the root of the newest block at or before slot `first_slot + i`: a
    // missed first slot repeats the newest block before the period, looked for only then.
    let mut newest = None;
    for b in fetched {
        match &b {
            Some(b) => newest = Some(b.root),
            None if newest.is_none() => {
                for back in 1..=LOOK_BACK.min(first_slot) {
                    if let Some(b) = src.block(first_slot - back).await? {
                        newest = Some(b.root);
                        break;
                    }
                }
            }
            None => {}
        }
        roots.push(newest.with_context(|| {
            format!(
                "no beacon block in the {LOOK_BACK} slots before period {period}: a node \
                 without that history (pruned or backfilling) is likelier than missed slots"
            )
        })?);
        blocks.push(b);
    }
    let tree = VectorTree::new(&roots);
    ensure!(
        tree.root() == *block_summary_root,
        "period {period}: the beacon node's blocks give block roots {}, historical_summaries \
         says {block_summary_root} (a node missing some of the period's blocks answers them as \
         missed slots)",
        tree.root()
    );

    let mut entries = vec![None; SLOTS_PER_PERIOD as usize];
    let mut found = BTreeMap::new();
    for (i, b) in blocks.iter().enumerate() {
        // A block before the Merge has an empty payload.
        let Some(b) = b.as_ref().filter(|b| !b.execution_block_hash.is_zero()) else {
            continue;
        };
        let Some(hash) = held.get(&b.execution_block_number) else {
            continue;
        };
        ensure!(
            *hash == b.execution_block_hash,
            "period {period}: block {} is {hash} in the dataset, the beacon block of slot {} \
             names {}",
            b.execution_block_number,
            b.slot,
            b.execution_block_hash
        );
        found.insert(b.execution_block_number, i);
        entries[i] = Some(Entry {
            beacon_block_root: b.root,
            roots_branch: tree.branch(i),
            execution_branch: b.execution_branch.clone(),
        });
    }
    ensure!(
        found.len() == held.len(),
        "period {period}: {} of the dataset's {} blocks have no beacon block",
        held.len() - found.len(),
        held.len()
    );
    let first = *held.keys().next().context("a period without blocks")?;
    let last = *held.keys().next_back().unwrap();
    Ok((entries, (first, last)))
}

#[cfg(test)]
mod tests {
    use super::super::beacon::{Fork, branch_root};
    use super::*;
    use alloy::primitives::keccak256;

    /// Made-up beacon blocks: one per slot except the missed ones, each tied to its execution
    /// block by a made-up branch.
    struct Fake {
        blocks: BTreeMap<u64, HashedBlock>,
    }

    impl BeaconSource for Fake {
        async fn block(&self, slot: u64) -> Result<Option<HashedBlock>> {
            Ok(self.blocks.get(&slot).cloned())
        }
    }

    const PERIOD: u64 = 1_700;

    fn fake(missed: &[u64]) -> (Fake, BTreeMap<u64, B256>) {
        let first = PERIOD * SLOTS_PER_PERIOD;
        let branch: Vec<B256> = (0..12u64).map(|i| keccak256(i.to_be_bytes())).collect();
        let mut blocks = BTreeMap::new();
        let mut held = BTreeMap::new();
        let mut number: u64 = 24_000_000;
        for slot in first - 3..first + SLOTS_PER_PERIOD {
            if missed.contains(&slot) {
                continue;
            }
            let hash = keccak256(number.to_be_bytes());
            let root = branch_root(&hash, &branch, Fork::Fulu.execution_gindex()).unwrap();
            blocks.insert(
                slot,
                HashedBlock {
                    slot,
                    root,
                    execution_block_number: number,
                    execution_block_hash: hash,
                    execution_branch: branch.clone(),
                },
            );
            if slot >= first {
                held.insert(number, hash);
            }
            number += 1;
        }
        (Fake { blocks }, held)
    }

    /// The period's `block_summary_root` from the fake chain.
    fn summary(f: &Fake) -> B256 {
        let first = PERIOD * SLOTS_PER_PERIOD;
        let mut newest = f.blocks[&(first - 1)].root;
        let roots: Vec<B256> = (first..first + SLOTS_PER_PERIOD)
            .map(|s| {
                if let Some(b) = f.blocks.get(&s) {
                    newest = b.root;
                }
                newest
            })
            .collect();
        VectorTree::new(&roots).root()
    }

    #[tokio::test]
    async fn entries_for_the_blocks_held() {
        let first = PERIOD * SLOTS_PER_PERIOD;
        // The period's first slot and one later are missed.
        let (f, held) = fake(&[first, first + 10]);
        let root = summary(&f);
        let (entries, (lo, hi)) = build(&f, &BeaconEras::mainnet(), PERIOD, &root, &held)
            .await
            .unwrap();
        assert_eq!(
            (lo, hi),
            (*held.keys().next().unwrap(), *held.keys().last().unwrap())
        );
        assert!(entries[0].is_none() && entries[10].is_none());
        let e = entries[11].as_ref().unwrap();
        // Slot 11 holds the period's tenth block: slots 0 and 10 are missed.
        let (_, h) = held.iter().nth(9).unwrap();
        e.verify_summaries(h, first + 11, Fork::Fulu, &root)
            .unwrap();
        assert_eq!(entries.iter().flatten().count(), held.len());
    }

    #[tokio::test]
    async fn the_beacon_node_is_checked() {
        let (f, held) = fake(&[]);
        let root = summary(&f);
        // A period before Capella has no historical summary.
        let e = build(&f, &BeaconEras::mainnet(), 757, &root, &held)
            .await
            .unwrap_err();
        assert!(e.to_string().contains("before Capella"), "{e}");
        // Another summary root: the node's blocks are not that period's.
        let e = build(&f, &BeaconEras::mainnet(), PERIOD, &B256::ZERO, &held)
            .await
            .unwrap_err();
        assert!(e.to_string().contains("historical_summaries"), "{e}");
        // A dataset block the beacon chain does not name.
        let mut other = held.clone();
        *other.values_mut().nth(5).unwrap() = B256::repeat_byte(1);
        let e = build(&f, &BeaconEras::mainnet(), PERIOD, &root, &other)
            .await
            .unwrap_err();
        assert!(e.to_string().contains("names"), "{e}");
        // A dataset block that is in no beacon block of the period.
        let mut extra = held.clone();
        extra.insert(1, B256::ZERO);
        let e = build(&f, &BeaconEras::mainnet(), PERIOD, &root, &extra)
            .await
            .unwrap_err();
        assert!(e.to_string().contains("no beacon block"), "{e}");
    }

    /// A local HTTP server answering its n-th connection with `responses[n]`, then closing it.
    /// Its request lines go to the channel returned.
    fn serve(responses: Vec<Vec<u8>>) -> (Url, std::sync::mpsc::Receiver<String>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/api", listener.local_addr().unwrap())
            .parse()
            .unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for response in responses {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 8192];
                let n = stream.read(&mut buf).unwrap_or(0);
                let line = String::from_utf8_lossy(&buf[..n]);
                let _ = tx.send(line.lines().next().unwrap_or("").to_string());
                let _ = stream.write_all(&response);
            }
        });
        (url, rx)
    }

    fn http(status: &str, kind: &str, version: &str, body: &[u8]) -> Vec<u8> {
        let mut r = format!(
            "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nEth-Consensus-Version: {version}\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        r.extend_from_slice(body);
        r
    }

    const FULU_SLOT: u64 = 13_164_600;

    #[tokio::test]
    async fn the_finalized_state_is_read_or_refused() {
        let api = |r: Vec<Vec<u8>>| BeaconBlocks::new(serve(r).0, BeaconEras::mainnet()).unwrap();
        // Refused for good: JSON, a fork without a layout, an unparseable SSZ, a 406; waited
        // for: a 404, a 408, a 425, a 429 or a 503.
        for (answer, refused_now) in [
            (http("200 OK", "application/json", "fulu", b"{}"), true),
            (
                http("200 OK", "application/octet-stream", "gloas", b"x"),
                true,
            ),
            (
                http("200 OK", "application/octet-stream", "fulu", b"short"),
                true,
            ),
            (http("406 Not Acceptable", "text/plain", "", b"no"), true),
            (
                http("408 Request Timeout", "text/plain", "", b"slow"),
                false,
            ),
            (http("425 Too Early", "text/plain", "", b"soon"), false),
            (
                http("429 Too Many Requests", "text/plain", "", b"later"),
                false,
            ),
            (http("404 Not Found", "application/json", "", b"{}"), false),
            (
                http("503 Service Unavailable", "text/plain", "", b"busy"),
                false,
            ),
        ] {
            let is_404 = answer.starts_with(b"HTTP/1.1 404");
            let e = api(vec![answer]).finalized_summaries().await.unwrap_err();
            assert_eq!(refused(&e), refused_now, "{e:#}");
            assert_eq!(not_found(&e), is_404, "{e:#}");
        }
        // A Fulu state, read with the fork the node names or, without the header, from its slot.
        let at = 2_736_649;
        let mut state = super::super::ssz::tests::fake_state(at + 576, at, Some(at + 52));
        let slot7 = state.clone();
        state[40..48].copy_from_slice(&FULU_SLOT.to_le_bytes());
        for version in ["fulu", ""] {
            let answer = http("200 OK", "application/octet-stream", version, &state);
            let (slot, roots) = api(vec![answer]).finalized_summaries().await.unwrap();
            assert_eq!((slot, roots.len()), (FULU_SLOT, 2), "{version:?}");
        }
        // Refused by the layout, by a slot before any fork read, and by the schedule: a Fulu
        // layout the node names, at a slot this build has in no fork.
        for (version, ssz, why) in [
            ("electra", &state, "offset"),
            ("", &slot7, "before any fork"),
            ("fulu", &slot7, "this build has it in"),
        ] {
            let answer = http("200 OK", "application/octet-stream", version, ssz);
            let e = api(vec![answer]).finalized_summaries().await.unwrap_err();
            assert!(refused(&e), "{version:?}: {e:#}");
            assert!(format!("{e:#}").contains(why), "{version:?}: {e:#}");
        }
        let synced = |syncing: &str| {
            let body = format!(r#"{{"data":{{"is_syncing":{syncing}}}}}"#);
            api(vec![http(
                "200 OK",
                "application/json",
                "",
                body.as_bytes(),
            )])
        };
        assert!(synced("false").synced().await.unwrap());
        assert!(!synced("true").synced().await.unwrap());
        let v = |slot: serde_json::Value| serde_json::json!({"data": {"header": {"message": {"slot": slot}}}});
        assert_eq!(header_slot(&v("15799488".into())).unwrap(), 15_799_488);
        assert_eq!(header_slot(&v(7.into())).unwrap(), 7);
        assert!(header_slot(&serde_json::json!({"data": {}})).is_err());
    }

    #[tokio::test]
    async fn the_beacon_api_client_checks_what_it_reads() {
        let ssz = super::super::ssz::tests::fixture(FULU_SLOT);
        let ok = || http("200 OK", "application/octet-stream", "fulu", &ssz);
        let api = |r: Vec<Vec<u8>>| BeaconBlocks::new(serve(r).0, BeaconEras::mainnet()).unwrap();
        // A block, asked for under the base's path (`new` adds the slash `join` needs), and a
        // missed slot.
        let (url, requests) = serve(vec![ok()]);
        let api0 = BeaconBlocks::new(url, BeaconEras::mainnet()).unwrap();
        let b = api0.block(FULU_SLOT).await.unwrap().unwrap();
        assert_eq!(b.execution_block_number, 23_935_741);
        assert_eq!(
            requests.recv().unwrap(),
            format!("GET /api/eth/v2/beacon/blocks/{FULU_SLOT} HTTP/1.1")
        );
        let none = http("404 Not Found", "application/json", "", b"{}");
        assert!(api(vec![none]).block(FULU_SLOT).await.unwrap().is_none());
        // A 500 is tried again (after 2 s).
        let busy = http("500 Internal Server Error", "text/plain", "", b"busy");
        assert!(
            api(vec![busy, ok()])
                .block(FULU_SLOT)
                .await
                .unwrap()
                .is_some()
        );
        // Refused at once, with one answer only (a retry would find no server): another fork,
        // JSON, another slot's block.
        for (answer, slot, says) in [
            (
                http("200 OK", "application/octet-stream", "electra", &ssz),
                FULU_SLOT,
                "this build has it in fulu",
            ),
            (
                http("200 OK", "application/json", "fulu", b"{}"),
                FULU_SLOT,
                "not SSZ",
            ),
            (ok(), FULU_SLOT + 1, "asked for slot"),
        ] {
            let e = api(vec![answer]).block(slot).await.unwrap_err();
            assert!(format!("{e:#}").contains(says), "{e:#}");
        }
        // A body announced past the cap is refused before it is read.
        let huge = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\n\
             Eth-Consensus-Version: fulu\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            BLOCK_MAX + 1
        );
        let e = api(vec![huge.into_bytes()])
            .block(FULU_SLOT)
            .await
            .unwrap_err();
        assert!(format!("{e:#}").contains("above"), "{e:#}");
    }

    #[test]
    fn a_url_with_a_query_and_permanent_errors() {
        let url = "http://localhost:5052/?key=secret".parse().unwrap();
        let e = BeaconBlocks::new(url, BeaconEras::mainnet()).err().unwrap();
        assert!(!format!("{e:#}").contains("secret"), "{e:#}");
        assert!(!transient(&anyhow::anyhow!("the node answered JSON")));
    }

    /// Against a real beacon node: `ETH2SWARM_BEACON=<url> cargo test -- --ignored
    /// beacon_api`: one Fulu block, hashed to its root.
    #[tokio::test]
    #[ignore = "needs a live beacon node (ETH2SWARM_BEACON)"]
    async fn beacon_api() {
        let url = std::env::var("ETH2SWARM_BEACON").expect("ETH2SWARM_BEACON");
        let api = BeaconBlocks::new(url.parse().unwrap(), BeaconEras::mainnet()).unwrap();
        let b = api.block(13_164_600).await.unwrap().unwrap();
        assert_eq!(
            b.root,
            "0x6dcba51812e7d8acfb494c02956a50be57411a37dc99f67342e02461f849e23c"
                .parse::<B256>()
                .unwrap()
        );
        assert!(b.execution_block_number > 23_000_000);
    }
}
