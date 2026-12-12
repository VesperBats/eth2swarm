//! The batches lc1's postage records prove, from `--lc1-postage-list` (docs/lc1-postage.md,
//! *Batch lists*): a JSON file the operator, the batch scripts and the rolling manager keep
//! current, re-read while the publisher runs, so a new or replaced batch needs no restart
//! and no release.
//!
//! ```json
//! {"batches": [
//!   {"dataset": "webapp", "batch": "e011be99…"},
//!   {"dataset": "head", "file": "batch-head"},
//!   {"dataset": "lc1 Gnosis per epoch", "ledger": "state/rolling-lc1.json"}
//! ]}
//! ```
//!
//! An entry names a batch (`batch`), a file that holds a batch ID in hex (`file`, as the
//! mainnet run's `batch-<index>`, rewritten by hand when the run switches batches), or a
//! rolling manager's ledger (`ledger`, docs/rolling-batches.md), whose current batch it
//! stands for, marked rolling. On a first read, a file or ledger that names no batch, or
//! cannot be read, leaves its entry out (logged); on a re-read one the list in use names
//! keeps that list for [`HOLD`] re-reads first ([`Source::refresh`]). `"rolling": true` marks
//! a batch named by `batch` or `file` as rolling too. A relative path is taken from the list
//! file's directory.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use alloy::primitives::B256;
use anyhow::{Context, Result, ensure};
use ethswarm_verify::lc1::batches::{BATCHES_MAX, BatchList, ListedBatch, label_ok};
use serde::Deserialize;
use tracing::{info, warn};

/// How often the file is read again.
pub const REREAD: Duration = Duration::from_secs(60);

/// What the postage records prove, at one moment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    /// The list a batch-list record publishes, `None` without `--lc1-postage-list` (no such
    /// record is written).
    pub listed: Option<BatchList>,
    /// Every batch proven: the list's, then the `--lc1-postage` batches it does not name.
    pub proven: Vec<B256>,
}

impl Snapshot {
    /// The `--lc1-postage` batches alone, without a list.
    pub fn fixed(batches: Vec<B256>) -> Self {
        Snapshot {
            listed: None,
            proven: batches,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    batches: Vec<Entry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    dataset: String,
    #[serde(default)]
    batch: Option<B256>,
    #[serde(default)]
    file: Option<PathBuf>,
    #[serde(default)]
    ledger: Option<PathBuf>,
    #[serde(default)]
    rolling: bool,
}

#[derive(Deserialize)]
struct Ledger {
    #[serde(default)]
    current: Option<B256>,
}

/// Reads `path`, resolving files and ledgers, with `extra` (`--lc1-postage`) proven besides.
/// A `file` or `ledger` that cannot be read is left out (logged).
pub fn read(path: &Path, extra: &[B256]) -> Result<Snapshot> {
    read_with(path, extra, None)
}

/// [`read`]; a re-read with `last`, the list in use: a `file` or `ledger` that is there but
/// cannot be read, or is gone while `last` lists its dataset, fails the whole read, so that a
/// rewrite of one keeps the last list instead of dropping a batch for an interval. One that
/// was never read is left out as by [`read`], and so is a ledger with no current batch yet.
fn read_with(path: &Path, extra: &[B256], last: Option<&Snapshot>) -> Result<Snapshot> {
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let file: File = serde_json::from_slice(&bytes)
        .with_context(|| format!("{} is not a batch list", path.display()))?;
    let base = path.parent().unwrap_or(Path::new("."));
    let mut list = BatchList::default();
    let strict = |p: &Path, dataset: &str| {
        last.is_some_and(|l| {
            p.exists()
                || l.listed
                    .as_ref()
                    .is_some_and(|l| l.batches.iter().any(|b| b.label == dataset))
        })
    };
    // A left-out entry is warned about on a first read; on a re-read only while the list in
    // use still has it (so once, not every minute), else logged at debug level.
    let was_listed = |dataset: &str| {
        last.is_none_or(|l| {
            l.listed
                .as_ref()
                .is_some_and(|l| l.batches.iter().any(|b| b.label == dataset))
        })
    };
    for (i, e) in file.batches.into_iter().enumerate() {
        let loud = was_listed(&e.dataset);
        macro_rules! left_out {
            ($($t:tt)*) => {
                if loud {
                    warn!($($t)*)
                } else {
                    tracing::debug!($($t)*)
                }
            };
        }
        ensure!(
            label_ok(&e.dataset),
            "{} entry {i}: dataset {:?} is not 1 to 40 letters, digits, spaces, _ . -",
            path.display(),
            e.dataset
        );
        let (id, rolling) = match (e.batch, e.file, e.ledger) {
            (Some(id), None, None) => (id, e.rolling),
            (None, Some(file), None) => {
                let file = base.join(file);
                let id = std::fs::read_to_string(&file)
                    .map_err(anyhow::Error::from)
                    .and_then(|t| Ok(t.trim().parse::<B256>()?));
                match id {
                    Ok(id) => (id, e.rolling),
                    Err(err) if strict(&file, &e.dataset) => {
                        return Err(err.context(format!("{} names no batch", file.display())));
                    }
                    Err(err) => {
                        left_out!(
                            "lc1 batch list: {} names no batch ({err:#}): {} left out",
                            file.display(),
                            e.dataset
                        );
                        continue;
                    }
                }
            }
            (None, None, Some(ledger)) => {
                let ledger = base.join(ledger);
                let current = std::fs::read(&ledger)
                    .map_err(anyhow::Error::from)
                    .and_then(|b| Ok(serde_json::from_slice::<Ledger>(&b)?.current));
                match current {
                    Ok(Some(id)) => (id, true),
                    Ok(None) => {
                        left_out!(
                            "lc1 batch list: {} has no current batch yet: {} left out",
                            ledger.display(),
                            e.dataset
                        );
                        continue;
                    }
                    Err(err) if strict(&ledger, &e.dataset) => {
                        return Err(err.context(format!("{} cannot be read", ledger.display())));
                    }
                    Err(err) => {
                        left_out!(
                            "lc1 batch list: {} cannot be read ({err:#}): {} left out",
                            ledger.display(),
                            e.dataset
                        );
                        continue;
                    }
                }
            }
            _ => anyhow::bail!(
                "{} entry {i} ({}): name one of batch, file and ledger",
                path.display(),
                e.dataset
            ),
        };
        ensure!(
            !list.batches.iter().any(|b| b.id == id),
            "{} lists batch {id} twice",
            path.display()
        );
        list.batches.push(ListedBatch {
            id,
            label: e.dataset,
            rolling,
        });
    }
    ensure!(
        list.batches.len() <= BATCHES_MAX,
        "{} lists {} batches, at most {BATCHES_MAX}",
        path.display(),
        list.batches.len()
    );
    list.check()?;
    let mut proven = list.ids();
    proven.extend(
        extra
            .iter()
            .filter(|b| !proven.contains(b))
            .copied()
            .collect::<Vec<_>>(),
    );
    ensure!(!proven.is_empty(), "{} names no batch", path.display());
    Ok(Snapshot {
        listed: Some(list),
        proven,
    })
}

/// `--lc1-postage-list`, read again every [`REREAD`]. A read that fails keeps the last
/// snapshot (and says so, again every hour while it lasts); a listed `file` or `ledger` still
/// unreadable after [`HOLD`] re-reads is left out instead. Only the first read must succeed.
pub struct Source {
    path: PathBuf,
    extra: Vec<B256>,
    current: Arc<Snapshot>,
    read_at: Instant,
    /// Re-reads that failed in a row, and when that was last logged.
    failing: u32,
    warned_at: Option<Instant>,
}

/// Re-reads that keep the last list (a file being rewritten) before a listed `file` or
/// `ledger` that is still gone or unreadable is left out, so the others stay current.
pub const HOLD: u32 = 5;
/// How often a failing re-read is logged again while it lasts.
const WARN_AGAIN: Duration = Duration::from_secs(3600);

impl Source {
    pub fn open(path: PathBuf, extra: Vec<B256>) -> Result<Self> {
        let current = Arc::new(read(&path, &extra)?);
        info!(
            "lc1 batch list: {} lists {} batches, {} proven",
            path.display(),
            current.listed.as_ref().map_or(0, |l| l.batches.len()),
            current.proven.len()
        );
        Ok(Source {
            path,
            extra,
            current,
            read_at: Instant::now(),
            failing: 0,
            warned_at: None,
        })
    }

    pub fn current(&self) -> Arc<Snapshot> {
        self.current.clone()
    }

    /// The snapshot, read again when [`REREAD`] has passed: `Some` when it changed.
    pub fn refresh(&mut self) -> Option<Arc<Snapshot>> {
        if self.read_at.elapsed() < REREAD {
            return None;
        }
        self.read_at = Instant::now();
        let strict = read_with(&self.path, &self.extra, Some(&self.current));
        let read = match strict {
            Err(e) if self.failing >= HOLD => {
                // Held long enough: what still cannot be read is left out (logged by `read`).
                warn!("lc1 batch list: still {e:#}; going on without it");
                read(&self.path, &self.extra)
            }
            r => r,
        };
        match read {
            Ok(s) => {
                if self.failing > 0 {
                    info!("lc1 batch list: {} reads again", self.path.display());
                    self.failing = 0;
                    self.warned_at = None;
                }
                if s == *self.current {
                    return None;
                }
                info!(
                    "lc1 batch list changed: {} batches listed, {} proven (from the next head on)",
                    s.listed.as_ref().map_or(0, |l| l.batches.len()),
                    s.proven.len()
                );
                self.current = Arc::new(s);
                Some(self.current.clone())
            }
            Err(e) => {
                self.failing += 1;
                if self.warned_at.is_none_or(|t| t.elapsed() >= WARN_AGAIN) {
                    warn!("lc1 batch list: keeping the last one: {e:#}");
                    self.warned_at = Some(Instant::now());
                }
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lc1-list-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn reads_batches_and_ledgers() {
        let d = dir("read");
        let a = B256::repeat_byte(0xaa);
        let r = B256::repeat_byte(0x77);
        let x = B256::repeat_byte(0x11);
        std::fs::write(
            d.join("rolling-lc1.json"),
            format!(r#"{{"current":"{r}","purchases":[]}}"#),
        )
        .unwrap();
        std::fs::write(d.join("empty.json"), r#"{"purchases":[]}"#).unwrap();
        let f = B256::repeat_byte(0xff);
        std::fs::write(d.join("batch-tx1"), format!("{}\n", alloy::hex::encode(f))).unwrap();
        std::fs::write(d.join("batch-bad"), "not a batch\n").unwrap();
        let path = d.join("list.json");
        // As the nuc's batch files hold them: no 0x.
        let bare = alloy::hex::encode(a);
        std::fs::write(
            &path,
            format!(
                r#"{{"batches":[{{"dataset":"head","batch":"{bare}"}},
                {{"dataset":"lc1 per epoch","ledger":"rolling-lc1.json"}},
                {{"dataset":"none yet","ledger":"empty.json"}},
                {{"dataset":"tx1","file":"batch-tx1"}},
                {{"dataset":"bad","file":"batch-bad"}},
                {{"dataset":"gone","ledger":"missing.json"}}]}}"#
            ),
        )
        .unwrap();
        let s = read(&path, &[x, a]).unwrap();
        let l = s.listed.unwrap();
        assert_eq!(l.ids(), vec![a, r, f]);
        assert_eq!(
            l.batches.iter().map(|b| b.rolling).collect::<Vec<_>>(),
            vec![false, true, false]
        );
        assert_eq!(l.batches[1].label, "lc1 per epoch");
        // The extra batch is proven, not listed; one the list names is not repeated.
        assert_eq!(s.proven, vec![a, r, f, x]);
    }

    #[test]
    fn refuses_a_list_that_is_wrong() {
        let d = dir("refuse");
        let path = d.join("list.json");
        let a = B256::repeat_byte(0xaa);
        for body in [
            format!(r#"{{"batches":[{{"dataset":"a/b","batch":"{a}"}}]}}"#),
            format!(
                r#"{{"batches":[{{"dataset":"a","batch":"{a}"}},{{"dataset":"b","batch":"{a}"}}]}}"#
            ),
            format!(r#"{{"batches":[{{"dataset":"a","batch":"{a}","ledger":"x.json"}}]}}"#),
            r#"{"batches":[{"dataset":"a"}]}"#.to_string(),
            r#"{"batches":[]}"#.to_string(),
            format!(r#"{{"batches":[{{"dataset":"a","batch":"{a}","extra":1}}]}}"#),
        ] {
            std::fs::write(&path, &body).unwrap();
            assert!(read(&path, &[]).is_err(), "{body}");
        }
        // No list at all, but a --lc1-postage batch: proven, none listed.
        std::fs::write(&path, r#"{"batches":[]}"#).unwrap();
        let s = read(&path, &[a]).unwrap();
        assert_eq!((s.listed.unwrap().batches.len(), s.proven), (0, vec![a]));
    }

    #[test]
    fn keeps_the_last_list_when_the_file_breaks() {
        let d = dir("keep");
        let path = d.join("list.json");
        let a = B256::repeat_byte(0xaa);
        let b = B256::repeat_byte(0xbb);
        std::fs::write(
            &path,
            format!(r#"{{"batches":[{{"dataset":"a","batch":"{a}"}}]}}"#),
        )
        .unwrap();
        let mut src = Source::open(path.clone(), vec![]).unwrap();
        assert!(src.refresh().is_none(), "not due yet");
        std::fs::write(&path, "{").unwrap();
        src.read_at -= REREAD;
        assert!(src.refresh().is_none());
        assert_eq!(src.current().proven, vec![a]);
        std::fs::write(
            &path,
            format!(r#"{{"batches":[{{"dataset":"b","batch":"{b}"}}]}}"#),
        )
        .unwrap();
        src.read_at -= REREAD;
        assert_eq!(src.refresh().unwrap().proven, vec![b]);
        src.read_at -= REREAD;
        assert!(src.refresh().is_none(), "unchanged");
        // A batch file that is being rewritten keeps the last list, not one without it.
        std::fs::write(d.join("batch-c"), alloy::hex::encode(a)).unwrap();
        std::fs::write(
            &path,
            format!(r#"{{"batches":[{{"dataset":"b","batch":"{b}"}},{{"dataset":"c","file":"batch-c"}}]}}"#),
        )
        .unwrap();
        src.read_at -= REREAD;
        assert_eq!(src.refresh().unwrap().proven, vec![b, a]);
        std::fs::write(d.join("batch-c"), "").unwrap();
        src.read_at -= REREAD;
        assert!(src.refresh().is_none());
        assert_eq!(src.current().proven, vec![b, a]);
        // Gone while listed: kept too (a rewrite by remove and create), for HOLD re-reads;
        // then left out, so that a change to the others goes on.
        std::fs::remove_file(d.join("batch-c")).unwrap();
        for _ in 1..HOLD {
            // (the empty file above was the first)
            src.read_at -= REREAD;
            assert!(src.refresh().is_none());
        }
        src.read_at -= REREAD;
        assert_eq!(src.refresh().unwrap().proven, vec![b]);
        std::fs::write(d.join("batch-c"), alloy::hex::encode(a)).unwrap();
        src.read_at -= REREAD;
        assert_eq!(src.refresh().unwrap().proven, vec![b, a]);
        // A file never read does not hold up a change to the others.
        std::fs::write(
            &path,
            format!(r#"{{"batches":[{{"dataset":"b","batch":"{a}"}},{{"dataset":"new","file":"batch-new"}}]}}"#),
        )
        .unwrap();
        src.read_at -= REREAD;
        assert_eq!(src.refresh().unwrap().proven, vec![a]);
    }
}
