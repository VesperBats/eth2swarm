//! The catalog (`docs/catalog-feed.md`): the JSON file that says where the datasets are,
//! parsed without I/O. It is the publisher's claim, never a proof: what a record holds is
//! verified by its dataset's own reader, whoever the catalog names.

use alloy_primitives::{Address, B256, hex};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;

/// The feed topic's string (the topic is its keccak256). The number is the major version.
pub const TOPIC: &str = "eth2swarm-catalog/1";
/// `schema`, the topic's major version: any other is refused.
pub const SCHEMA: u64 = 1;
/// The largest file, and the largest manifest node, a reader takes.
pub const MAX_FILE: u64 = 64 << 10;
/// The file's path in its manifest.
pub const FILE: &str = "catalog.json";

/// The largest integer read: JavaScript's readers hold numbers up to 2^53 − 1 exactly.
const MAX_INT: u64 = (1 << 53) - 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dataset {
    Lc1,
    Blocks1,
    Tx1,
    Addr1,
    State1,
    Control1,
    Head,
    Addr1Tip,
}

impl Dataset {
    pub const ALL: [Dataset; 8] = [
        Dataset::Lc1,
        Dataset::Blocks1,
        Dataset::Tx1,
        Dataset::Addr1,
        Dataset::State1,
        Dataset::Control1,
        Dataset::Head,
        Dataset::Addr1Tip,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Dataset::Lc1 => "lc1",
            Dataset::Blocks1 => "blocks1",
            Dataset::Tx1 => "tx1",
            Dataset::Addr1 => "addr1",
            Dataset::State1 => "state1",
            Dataset::Control1 => "control1",
            Dataset::Head => "head",
            Dataset::Addr1Tip => "addr1-tip",
        }
    }

    /// The record kinds this repository's readers read in the dataset: `ethswarm-verify`, the
    /// wasm module and its JavaScript. An entry that lists another one needs a newer reader.
    /// A kind is added here once one of them reads it, not with its codec.
    pub fn known_kinds(self) -> &'static [u64] {
        match self {
            // update, finality, optimistic, summaries, bootstrap; a postage publisher's
            // proofs, fill levels and batch lists.
            Dataset::Lc1 => &[16, 17, 18, 19, 20, 31, 34, 46],
            // header, origin, group, period, end, and the header with packed files.
            Dataset::Blocks1 => &[11, 12, 13, 14, 15, 28],
            // addr1's head record, and tx1's slice and bucket.
            Dataset::Tx1 => &[6, 9, 10],
            Dataset::Addr1 => &[4, 5, 6],
            // The base, its storage and code, the versions of accounts and of storage, and
            // the small codes in the slices with their versions.
            Dataset::State1 => &[
                21, 22, 23, 24, 25, 26, 30, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 47, 48, 49,
            ],
            // part, bucket, head.
            Dataset::Control1 => &[50, 51, 52],
            // lc1's optimistic records, blocks1's tip records, plain and packed.
            Dataset::Head => &[18, 27, 29],
            // The anchor and the bucket. An entry of its own, not in the head's: a reader
            // without the index keeps the newest blocks.
            Dataset::Addr1Tip => &[7, 8],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Grows with the chain.
    Live,
    /// Complete, no longer grows.
    Ended,
    /// Replaced by another entry and not extended.
    Retiring,
}

impl Status {
    pub const ALL: [Status; 3] = [Status::Live, Status::Ended, Status::Retiring];

    pub fn name(self) -> &'static str {
        match self {
            Status::Live => "live",
            Status::Ended => "ended",
            Status::Retiring => "retiring",
        }
    }
}

/// What an entry covers, in its dataset's own terms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Coverage {
    /// blocks1, tx1, addr1: the first and the last block (`None`: it grows). control1: the
    /// first and the last block it says who controls what at.
    Blocks { first: u64, last: Option<u64> },
    /// lc1: the oldest sync-committee period with an update record.
    Periods { first: u64 },
    /// state1: the base's block, the last block with a version, and whether accounts and
    /// storage are followed after the base.
    State {
        base: u64,
        last: Option<u64>,
        accounts: bool,
        storage: bool,
    },
    /// head, addr1-tip: the newest blocks only.
    Newest,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub dataset: Dataset,
    pub chain: u64,
    pub owner: Address,
    pub status: Status,
    pub coverage: Coverage,
    pub kinds: Vec<u64>,
    /// The day its first batch runs out, days since 1970-01-01.
    pub paid_until: Option<u64>,
    pub rolling: bool,
    pub batches: Vec<B256>,
}

impl Entry {
    /// The kinds it lists that this repository's readers do not read.
    pub fn unknown_kinds(&self) -> Vec<u64> {
        let known = self.dataset.known_kinds();
        let mut out = self.kinds.clone();
        out.retain(|k| !known.contains(k));
        out
    }
}

/// The feed that replaces this one: its owner and its topic's string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Moved {
    pub owner: Address,
    pub topic: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Catalog {
    /// Unix seconds.
    pub updated: u64,
    pub moved_to: Option<Moved>,
    pub entries: Vec<Entry>,
    /// The entries left out, as `dataset (status)`: a name or a status this version does
    /// not know.
    pub skipped: Vec<String>,
}

/// Parses `catalog.json`. Another `schema`, a file that is no catalog and an entry whose
/// known fields are malformed are refused whole (the reader goes on with the file it kept);
/// unknown fields are ignored, and an entry of an unknown dataset or status is skipped.
pub fn parse(file: &[u8]) -> Result<Catalog> {
    ensure!(
        file.len() as u64 <= MAX_FILE,
        "a catalog of {} bytes, above {MAX_FILE}",
        file.len()
    );
    let v: Value = serde_json::from_slice(file).context("the catalog is not JSON")?;
    ensure!(v.is_object(), "the catalog is not an object");
    let schema = int(&v, "schema")?;
    ensure!(
        schema == SCHEMA,
        "catalog schema {schema}, this reader reads {SCHEMA}"
    );
    let updated = parse_time(text(&v, "updated")?)?;
    let moved_to = match present(&v, "movedTo") {
        None => None,
        Some(m) => Some(Moved {
            owner: address(m).context("movedTo")?,
            topic: text(m, "topic").context("movedTo")?.to_string(),
        }),
    };
    let list = v["datasets"].as_array().context("datasets: not a list")?;
    let (mut entries, mut skipped) = (Vec::new(), Vec::new());
    for (i, e) in list.iter().enumerate() {
        let name = text(e, "dataset").with_context(|| format!("dataset {i}"))?;
        let status = text(e, "status").with_context(|| format!("dataset {i} ({name})"))?;
        match (
            Dataset::ALL.into_iter().find(|d| d.name() == name),
            Status::ALL.into_iter().find(|s| s.name() == status),
        ) {
            (Some(d), Some(s)) => {
                entries.push(entry(e, d, s).with_context(|| format!("dataset {i} ({name})"))?)
            }
            _ => skipped.push(format!("{name} ({status})")),
        }
    }
    Ok(Catalog {
        updated,
        moved_to,
        entries,
        skipped,
    })
}

fn entry(v: &Value, dataset: Dataset, status: Status) -> Result<Entry> {
    let last = |first: u64| -> Result<Option<u64>> {
        if present(v, "last").is_none() {
            return Ok(None);
        }
        let last = int(v, "last")?;
        ensure!(last >= first, "last {last} is below {first}");
        Ok(Some(last))
    };
    let coverage = match dataset {
        Dataset::Blocks1 | Dataset::Tx1 | Dataset::Addr1 | Dataset::Control1 => {
            let first = int(v, "first")?;
            Coverage::Blocks {
                first,
                last: last(first)?,
            }
        }
        Dataset::Lc1 => Coverage::Periods {
            first: int(v, "firstPeriod")?,
        },
        Dataset::State1 => {
            let base = int(v, "base")?;
            let versions = |k: &str| {
                v["versions"][k]
                    .as_bool()
                    .with_context(|| format!("versions.{k}: not true or false"))
            };
            Coverage::State {
                base,
                last: last(base)?,
                accounts: versions("accounts")?,
                storage: versions("storage")?,
            }
        }
        Dataset::Head | Dataset::Addr1Tip => Coverage::Newest,
    };
    let kinds = v["kinds"]
        .as_array()
        .context("kinds: not a list")?
        .iter()
        .map(|k| k.as_u64().filter(|k| *k <= MAX_INT))
        .collect::<Option<Vec<_>>>()
        .context("kinds: not all are numbers")?;
    ensure!(!kinds.is_empty(), "kinds: empty");
    let paid_until = match present(v, "paidUntil") {
        None => None,
        Some(_) => Some(parse_day(text(v, "paidUntil")?).context("paidUntil")?),
    };
    let rolling = match present(v, "rolling") {
        None => false,
        Some(r) => r.as_bool().context("rolling: not true or false")?,
    };
    let batches = match present(v, "batches") {
        None => Vec::new(),
        Some(b) => b
            .as_array()
            .context("batches: not a list")?
            .iter()
            .map(|b| b.as_str().and_then(batch_id))
            .collect::<Option<Vec<_>>>()
            .context("batches: not all are 64 lower-case hex digits")?,
    };
    let chain = int(v, "chain")?;
    ensure!(chain > 0, "chain 0");
    Ok(Entry {
        dataset,
        chain,
        owner: address(v)?,
        status,
        coverage,
        kinds,
        paid_until,
        rolling,
        batches,
    })
}

/// A field that is there and not null.
fn present<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.get(key).filter(|x| !x.is_null())
}

fn text<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v[key]
        .as_str()
        .with_context(|| format!("{key}: not a string"))
}

fn int(v: &Value, key: &str) -> Result<u64> {
    v[key]
        .as_u64()
        .filter(|n| *n <= MAX_INT)
        .with_context(|| format!("{key}: not a whole number"))
}

/// `owner`: `0x` and 40 hex digits in either case (no checksum is asked for).
fn address(v: &Value) -> Result<Address> {
    let s = text(v, "owner")?;
    s.strip_prefix("0x")
        .filter(|h| h.len() == 40 && h.bytes().all(|b| b.is_ascii_hexdigit()))
        .and_then(|h| hex::decode(h).ok())
        .map(|b| Address::from_slice(&b))
        .with_context(|| format!("owner: not an address: {s:?}"))
}

fn batch_id(s: &str) -> Option<B256> {
    let lower = s
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    (s.len() == 64 && lower)
        .then(|| hex::decode(s).ok())
        .flatten()
        .map(|b| B256::from_slice(&b))
}

// ---- dates (UTC, proleptic Gregorian) ----

/// Days since 1970-01-01 of a date (Howard Hinnant's `days_from_civil`), years from 1970.
fn days(y: u64, m: u64, d: u64) -> u64 {
    let y = if m <= 2 { y - 1 } else { y };
    let (era, yoe) = (y / 400, y % 400);
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

/// The day `day` (since 1970-01-01) as `YYYY-MM-DD`.
pub fn format_day(day: u64) -> String {
    let z = day + 719_468;
    let (era, doe) = (z / 146_097, z % 146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = era * 400 + yoe + u64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

/// `YYYY-MM-DD` as days since 1970-01-01; a day the calendar does not have is refused.
pub fn parse_day(s: &str) -> Result<u64> {
    let day = (|| {
        let b = s.as_bytes();
        let shape = b.len() == 10
            && b.iter().enumerate().all(|(i, c)| {
                matches!(i, 4 | 7) == (*c == b'-') && (*c == b'-' || c.is_ascii_digit())
            });
        if !shape {
            return None;
        }
        let (y, m, d) = (
            s[..4].parse().ok()?,
            s[5..7].parse().ok()?,
            s[8..].parse().ok()?,
        );
        (y >= 1970 && (1..=12).contains(&m) && (1..=31).contains(&d)).then(|| days(y, m, d))
    })();
    match day {
        // The calendar's own days only (31 February comes back as another one).
        Some(day) if format_day(day) == s => Ok(day),
        _ => bail!("not a date (YYYY-MM-DD): {s:?}"),
    }
}

/// Unix seconds as `2026-12-22T16:00:00Z`.
pub fn format_time(t: u64) -> String {
    let s = t % 86_400;
    format!(
        "{}T{:02}:{:02}:{:02}Z",
        format_day(t / 86_400),
        s / 3600,
        s / 60 % 60,
        s % 60
    )
}

/// `2026-12-22T16:00:00Z` (UTC, to the second) as unix seconds.
pub fn parse_time(s: &str) -> Result<u64> {
    let t = (|| {
        let day = parse_day(s.get(..10)?).ok()?;
        let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<u64>().ok();
        Some(day * 86_400 + n(11..13)? * 3600 + n(14..16)? * 60 + n(17..19)?)
    })();
    match t {
        // Only this one spelling.
        Some(t) if format_time(t) == s => Ok(t),
        _ => bail!("not a UTC time (YYYY-MM-DDTHH:MM:SSZ): {s:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The example of `docs/catalog-feed.md`.
    fn example() -> Value {
        let doc = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../docs/catalog-feed.md"
        ))
        .unwrap();
        let from = doc.find("```json\n").unwrap() + 8;
        let len = doc[from..].find("```").unwrap();
        serde_json::from_str(&doc[from..from + len]).unwrap()
    }

    fn read(v: &Value) -> Result<Catalog> {
        parse(&serde_json::to_vec(v).unwrap())
    }

    #[test]
    fn a_control1_entry_has_the_blocks_it_answers_for() {
        let mut v = example();
        v["datasets"] = json!([{
            "dataset": "control1", "chain": 1, "status": "live",
            "owner": "0xf234bf24d08b794704a2ef11d60ffe967a904d16",
            "first": 26_570_431, "last": null, "kinds": [50, 51, 52, 53],
        }]);
        let c = read(&v).unwrap();
        assert_eq!(c.entries[0].dataset, Dataset::Control1);
        assert_eq!(c.entries[0].unknown_kinds(), vec![53]);
        let grows = Coverage::Blocks {
            first: 26_570_431,
            last: None,
        };
        assert_eq!(c.entries[0].coverage, grows);
    }

    #[test]
    fn reads_the_documents_example() {
        let c = read(&example()).unwrap();
        assert_eq!(format_time(c.updated), "2026-12-22T16:00:00Z");
        assert_eq!((c.moved_to, c.skipped.len(), c.entries.len()), (None, 0, 6));
        assert!(c.entries.iter().all(|e| e.unknown_kinds().is_empty()));
        assert_eq!(c.entries[0].coverage, Coverage::Periods { first: 1053 });
        assert_eq!(
            c.entries[1].coverage,
            Coverage::Blocks {
                first: 26_570_380,
                last: None
            }
        );
        assert!(c.entries[4].rolling && c.entries[4].paid_until.is_none());
        let s = &c.entries[5];
        assert_eq!(
            s.coverage,
            Coverage::State {
                base: 26_651_700,
                last: None,
                accounts: true,
                storage: false
            }
        );
        assert_eq!(format_day(s.paid_until.unwrap()), "2027-02-04");
        assert_eq!(s.batches.len(), 2);
    }

    /// state1's kinds that have a codec here and that no reader reads yet. A kind moves from
    /// here to `known_kinds` with the first reader that reads it.
    const STATE1_NOT_READ_YET: [u64; 0] = [];

    /// Every `pub const KIND_…` of `src/state1`, read from the source, is in `known_kinds` or
    /// named above: one forgotten in both would make a reader skip an entry it can read.
    #[test]
    fn knows_every_kind_of_state1() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/src/state1");
        let mut kinds: Vec<u64> = vec![];
        for file in std::fs::read_dir(dir).unwrap() {
            let path = file.unwrap().path();
            if path.extension().is_none_or(|e| e != "rs") {
                continue;
            }
            let source = std::fs::read_to_string(path).unwrap();
            for line in source.lines() {
                if let Some(l) = line.trim().strip_prefix("pub const KIND_") {
                    let value = l.split_once("u8 = ").unwrap().1;
                    kinds.push(value.trim_end_matches(';').parse().unwrap());
                }
            }
        }
        kinds.sort();
        let mut accounted = Dataset::State1.known_kinds().to_vec();
        accounted.extend(STATE1_NOT_READ_YET);
        accounted.sort();
        assert_eq!(kinds, accounted);
    }

    /// The same of addr1's tip index: every `const KIND_…` of `src/addr/tip.rs`.
    #[test]
    fn knows_every_kind_of_addr1s_tip_index() {
        let source = include_str!("addr/tip.rs");
        let mut kinds: Vec<u64> = source
            .lines()
            .filter_map(|l| l.split_once("const KIND_")?.1.split_once("u8 = "))
            .map(|(_, v)| v.trim_end_matches(';').parse().unwrap())
            .collect();
        kinds.sort();
        assert_eq!(kinds, Dataset::Addr1Tip.known_kinds());
    }

    /// A reader that does not know the tip index loses its entry, not the head's.
    #[test]
    fn the_tip_index_is_an_entry_of_its_own() {
        let mut v = example();
        let mut tip = v["datasets"][4].clone();
        tip["dataset"] = json!("addr1-tip");
        tip["kinds"] = json!([7, 8, 99]);
        v["datasets"].as_array_mut().unwrap().push(tip);
        let c = read(&v).unwrap();
        let tip = c.entries.last().unwrap();
        assert_eq!(
            (tip.dataset, &tip.coverage),
            (Dataset::Addr1Tip, &Coverage::Newest)
        );
        assert_eq!(tip.unknown_kinds(), [99]);
        assert_eq!(c.entries[4].dataset, Dataset::Head);
        assert!(c.entries[4].unknown_kinds().is_empty());
    }

    #[test]
    fn a_later_minor_version_still_reads() {
        let mut v = example();
        v["note"] = json!("new");
        v["datasets"][0]["note"] = json!([1]);
        v["datasets"][1]["dataset"] = json!("blocks2");
        v["datasets"][2]["status"] = json!("paused");
        v["datasets"][3]["kinds"] = json!([4, 5, 6, 99]);
        // A postage publisher's lc1 (docs/lc1-postage.md).
        v["datasets"][0]["kinds"] = json!([16, 17, 18, 19, 20, 31, 34, 46]);
        // An unknown dataset's fields are its own.
        v["datasets"][1]["owner"] = json!(7);
        // Either case of an owner.
        v["datasets"][5]["owner"] = json!("0xD942F11E5F5CB9ACA57AC15A298E6D478A1CC457");
        let c = read(&v).unwrap();
        assert_eq!(c.skipped, ["blocks2 (live)", "tx1 (paused)"]);
        assert_eq!(c.entries.len(), 4);
        assert!(c.entries[0].unknown_kinds().is_empty());
        assert_eq!(c.entries[1].unknown_kinds(), [99]);
        assert_eq!(
            format!("{:#x}", c.entries[3].owner),
            "0xd942f11e5f5cb9aca57ac15a298e6d478a1cc457"
        );
    }

    #[test]
    fn follows_where_it_moved() {
        let mut v = example();
        let owner = v["datasets"][0]["owner"].clone();
        v["movedTo"] = json!({"owner": owner, "topic": "eth2swarm-catalog/2"});
        assert_eq!(
            read(&v).unwrap().moved_to.unwrap().topic,
            "eth2swarm-catalog/2"
        );
        v["movedTo"] = json!({"owner": owner});
        assert!(read(&v).is_err());
    }

    #[test]
    fn refuses_what_is_no_catalog() {
        let cases: [(&str, Value); 15] = [
            ("/schema", json!(2)),
            ("/schema", json!("1")),
            ("/updated", json!("2026-12-22")),
            ("/updated", json!("2026-12-22T24:00:00Z")),
            ("/datasets", json!({})),
            ("/datasets/0/owner", json!("0xf234")),
            // 40 characters, of which the decoder would drop two more.
            (
                "/datasets/0/owner",
                json!(format!("0x0x{}", "ab".repeat(19))),
            ),
            (
                "/movedTo",
                json!({"owner": format!("0x0x{}", "ab".repeat(19)), "topic": "t"}),
            ),
            ("/datasets/0/chain", json!(-1)),
            ("/datasets/0/kinds", json!([])),
            ("/datasets/0/firstPeriod", json!(1.5)),
            ("/datasets/0/paidUntil", json!("2027-02-30")),
            ("/datasets/0/batches/0", json!("0x00")),
            ("/datasets/1/last", json!(5)),
            ("/datasets/5/versions", json!(true)),
        ];
        for (at, value) in cases {
            let mut v = example();
            *v.pointer_mut(at).unwrap() = value.clone();
            assert!(read(&v).is_err(), "{at} = {value} was taken");
        }
        assert!(parse(b"[]").is_err());
        assert!(parse(b"{").is_err());
        let mut large = serde_json::to_vec(&example()).unwrap();
        large.resize(MAX_FILE as usize, b' ');
        assert!(parse(&large).is_ok());
        large.push(b' ');
        assert!(parse(&large).is_err());
    }

    #[test]
    fn dates() {
        for (day, s) in [
            (0, "1970-01-01"),
            (11_016, "2000-02-29"),
            (20_809, "2026-12-22"),
        ] {
            assert_eq!(format_day(day), s);
            assert_eq!(parse_day(s).unwrap(), day);
        }
        for day in 0..60_000 {
            assert_eq!(parse_day(&format_day(day)).unwrap(), day);
        }
        for bad in [
            "1969-12-31",
            "2027-02-29",
            "2027-13-01",
            "2027-1-01",
            "+027-01-01",
            "2027/01/01",
            "",
        ] {
            assert!(parse_day(bad).is_err(), "{bad}");
        }
        assert_eq!(parse_time("1970-01-02T00:00:01Z").unwrap(), 86_401);
        for bad in [
            "2026-12-22T16:00:00",
            "2026-12-22 16:00:00Z",
            "2026-12-22T16:60:00Z",
            "2026-12-22T16:00:00é",
        ] {
            assert!(parse_time(bad).is_err(), "{bad}");
        }
    }
}
