//! `ethswarm catalog`: builds, checks and publishes the catalog feed
//! (`docs/catalog-feed.md`), the JSON file that tells other apps where the datasets are.
//!
//! The input is a **list**, the file's `datasets` (and `movedTo`) without `paidUntil`, which
//! comes from the batches. [`check`] reads every entry's records and batches before it is
//! written, [`publish`] writes the feed's updates one version each.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use alloy::primitives::{Address, B256, keccak256};
use alloy::signers::local::PrivateKeySigner;
use alloy::transports::http::reqwest::Url;
use anyhow::{Context, Result, ensure};
use ethswarm_verify::catalog::{
    self as format, Catalog, Coverage, Dataset, Entry, Moved, SCHEMA, Status, TOPIC, format_day,
    format_time,
};
use serde_json::{Value, json};

use crate::swarm::bee::Bee;
use crate::swarm::bzz::Feed;

mod check;
#[cfg(test)]
mod node_fixture;
mod publish;
#[cfg(test)]
mod tests;

#[derive(clap::Subcommand)]
pub enum Command {
    /// Checks a list and prints the catalog.json it makes: every entry's records are read
    /// back, `paidUntil` comes from the batches of --bee. Writes nothing to Swarm.
    Build {
        /// The list of datasets (docs/catalog-feed.md, "The software").
        list: PathBuf,
        /// The node the datasets' records are read through (default --bee): another node or a
        /// gateway shows that they are on the network, not only in --bee's store.
        #[arg(long)]
        check_bee: Option<Url>,
        /// Write the file here instead of printing it.
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Writes the next feed update when the list, a batch's end or a week's age asks for one:
    /// an update an earlier run left unfinished first, with the same bytes. Safe to run daily.
    Publish {
        /// The list of datasets.
        list: PathBuf,
        /// The directory holding every update written so far. Without it the feed cannot be
        /// continued: keep a copy.
        #[arg(long)]
        state: PathBuf,
        /// The feed's own postage batch on --bee (immutable).
        #[arg(long)]
        batch: B256,
        /// Another node or a gateway each update must read back through. Required but on a
        /// test stack (a node reporting chain 1337).
        #[arg(long)]
        check_bee: Option<Url>,
        /// Private key of the feed's owner, used for nothing else.
        #[arg(long, env = "ETH2SWARM_KEY", hide_env_values = true)]
        key: String,
        /// Start the feed: required for update 0 only, refused after it.
        #[arg(long)]
        first: bool,
        /// Seconds an update may take to read back through --check-bee.
        #[arg(long, default_value_t = 900)]
        confirm_wait: u64,
    },
    /// Stamps every update from 0 on again on another batch, before the feed's batch runs out:
    /// a reader without a saved index starts at update 0.
    Restamp {
        #[arg(long)]
        state: PathBuf,
        /// The new batch on --bee (immutable).
        #[arg(long)]
        batch: B256,
        #[arg(long)]
        check_bee: Option<Url>,
        #[arg(long, default_value_t = 900)]
        confirm_wait: u64,
    },
    /// Reads the newest catalog of a feed from --bee, checked down to its owner's signature.
    Show {
        /// The feed's owner.
        owner: Address,
    },
    /// Prints an owner's feed: its topic, feed manifest and ENS content hash. Reads nothing.
    Feed {
        /// The feed's owner (or its key, below).
        #[arg(required_unless_present = "key")]
        owner: Option<Address>,
        /// The owner's private key, to learn its address. Not looked at with an owner given.
        #[arg(long, env = "ETH2SWARM_KEY", hide_env_values = true)]
        key: Option<String>,
    },
}

pub async fn run(bee: &Bee, command: Command) -> Result<()> {
    let other = |url: Option<Url>| url.map(Bee::new).transpose();
    match command {
        Command::Build {
            list,
            check_bee,
            out,
        } => {
            let list = List::load(&list)?;
            let check_bee = other(check_bee)?;
            let read = check_bee.as_ref().unwrap_or(bee);
            let now = unix_now()?;
            let entries = check::entries(read, bee, &list.entries, now).await?;
            let file = render(now, list.moved_to.as_ref(), &entries)?;
            match out {
                Some(p) => {
                    std::fs::write(&p, &file).with_context(|| format!("writing {}", p.display()))?
                }
                None => print!("{file}"),
            }
        }
        Command::Publish {
            list,
            state,
            batch,
            check_bee,
            key,
            first,
            confirm_wait,
        } => {
            let list = List::load(&list)?;
            let key = signer(&key)?;
            let p = publish::Publisher {
                bee: bee.clone(),
                check_bee: other(check_bee)?,
                batch,
                confirm: std::time::Duration::from_secs(confirm_wait),
            };
            let r = p.publish(&state, &key, &list, first, unix_now()?).await?;
            let feed = feed_of(key.address());
            match r {
                publish::Outcome::Written { index, why } => {
                    println!("update {index} written ({why})")
                }
                publish::Outcome::Current { index } => {
                    println!("update {index} is current: nothing written")
                }
            }
            print_feed(&feed)?;
        }
        Command::Restamp {
            state,
            batch,
            check_bee,
            confirm_wait,
        } => {
            let p = publish::Publisher {
                bee: bee.clone(),
                check_bee: other(check_bee)?,
                batch,
                confirm: std::time::Duration::from_secs(confirm_wait),
            };
            let n = p.restamp(&state).await?;
            println!("{n} updates stamped on batch {}", alloy::hex::encode(batch));
        }
        Command::Show { owner } => {
            let (index, file) = publish::newest(bee, &feed_of(owner)).await?;
            let c = format::parse(&file)?;
            println!("update {index}, made {}", format_time(c.updated));
            println!("{}", std::str::from_utf8(&file)?);
        }
        Command::Feed { owner, key } => {
            let owner = match owner {
                Some(owner) => owner,
                None => signer(&key.context("no owner")?)?.address(),
            };
            print_feed(&feed_of(owner))?
        }
    }
    Ok(())
}

/// The signer of a private key.
fn signer(key: &str) -> Result<PrivateKeySigner> {
    (key.trim().parse().ok()).context("the key (ETH2SWARM_KEY) is not a private key")
}

/// The catalog feed of `owner`.
pub fn feed_of(owner: Address) -> Feed {
    Feed {
        owner,
        topic: keccak256(TOPIC.as_bytes()),
    }
}

fn print_feed(feed: &Feed) -> Result<()> {
    let (manifest, _) = crate::site_publish::feed_manifest(feed)?;
    let hex = alloy::hex::encode(manifest);
    println!(
        "feed owner {:#x}, topic {TOPIC} ({})",
        feed.owner, feed.topic
    );
    println!("feed manifest {hex}");
    // EIP-1577: the Swarm namespace, a CIDv1 of a Swarm manifest, its keccak256.
    println!("ENS content hash bzz://{hex} (0xe40101fa011b20{hex})");
    Ok(())
}

fn unix_now() -> Result<u64> {
    Ok(std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs())
}

/// What the publisher is given: the datasets, and where the feed moves, if it does.
#[derive(Debug, Clone)]
pub struct List {
    pub moved_to: Option<Moved>,
    pub entries: Vec<Entry>,
}

impl List {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        Self::parse(&text).with_context(|| format!("{}", path.display()))
    }

    /// Parses a list and refuses what a reader would only skip: an unknown field, dataset or
    /// status, and an entry whose fields do not fit its status.
    pub fn parse(text: &[u8]) -> Result<Self> {
        let mut v: Value = serde_json::from_slice(text).context("the list is not JSON")?;
        fields(&v, &["movedTo", "datasets"]).context("the list")?;
        if v.get("movedTo").is_some_and(|m| !m.is_null()) {
            fields(&v["movedTo"], &["owner", "topic"]).context("movedTo")?;
        }
        for e in v["datasets"].as_array().context("datasets: not a list")? {
            let name = e["dataset"].as_str().unwrap_or("a dataset without a name");
            let own: &[&str] = match name {
                "blocks1" | "tx1" | "addr1" | "control1" => &["first", "last"],
                "lc1" => &["firstPeriod"],
                "state1" => &["base", "last", "versions"],
                _ => &[],
            };
            let common = [
                "dataset", "chain", "owner", "status", "kinds", "rolling", "batches",
            ];
            fields(e, &[&common[..], own].concat())
                .with_context(|| format!("{name} (paidUntil is computed, never given)"))?;
            if name == "state1" {
                fields(&e["versions"], &["accounts", "storage"])
                    .with_context(|| format!("{name}: versions"))?;
            }
        }
        // The catalog's own parser reads the rest.
        v["schema"] = json!(SCHEMA);
        v["updated"] = json!(format_time(0));
        let c = format::parse(&serde_json::to_vec(&v)?)?;
        ensure!(c.skipped.is_empty(), "unknown: {}", c.skipped.join(", "));
        ensure!(!c.entries.is_empty(), "no datasets");
        for (i, e) in c.entries.iter().enumerate() {
            fits(e).with_context(|| label(e))?;
            ensure!(
                !c.entries[..i]
                    .iter()
                    .any(|o| (o.dataset, o.chain, o.owner) == (e.dataset, e.chain, e.owner)),
                "{}: listed twice (one key publishes one dataset of a name per chain)",
                label(e)
            );
            let live_head = |o: &Entry| {
                (o.dataset, o.status) == (Dataset::Head, Status::Live)
                    && (o.chain, o.owner) == (e.chain, e.owner)
            };
            ensure!(
                e.dataset != Dataset::Addr1Tip
                    || (e.status == Status::Live && c.entries.iter().any(live_head)),
                "{}: only live, beside the live head of its owner, whose blocks it indexes",
                label(e)
            );
        }
        Ok(Self {
            moved_to: c.moved_to,
            entries: c.entries,
        })
    }
}

fn fields(v: &Value, known: &[&str]) -> Result<()> {
    let o = v.as_object().context("not an object")?;
    if let Some(k) = o.keys().find(|k| !known.contains(&k.as_str())) {
        anyhow::bail!("unknown field {k:?}");
    }
    Ok(())
}

/// Whether an entry's fields fit each other, as `docs/catalog-feed.md` defines them.
fn fits(e: &Entry) -> Result<()> {
    ensure!(
        e.kinds.windows(2).all(|w| w[0] < w[1]) && e.kinds.iter().all(|k| *k <= 255),
        "kinds: not ascending bytes"
    );
    let last = match e.coverage {
        Coverage::Blocks { last, .. } | Coverage::State { last, .. } => Some(last),
        _ => None,
    };
    match (e.status, last) {
        (Status::Live, Some(Some(_))) => anyhow::bail!("live, but with a last block"),
        (Status::Ended | Status::Retiring, Some(None)) => {
            anyhow::bail!("{}, but without a last block", e.status.name())
        }
        _ => {}
    }
    if e.rolling {
        ensure!(
            e.batches.is_empty(),
            "rolling: its batches are replaced, none is listed"
        );
    } else {
        ensure!(!e.batches.is_empty(), "no batches (and not rolling)");
    }
    let mut seen = e.batches.clone();
    seen.sort();
    seen.dedup();
    ensure!(seen.len() == e.batches.len(), "a batch listed twice");
    Ok(())
}

/// An entry's name in messages.
fn label(e: &Entry) -> String {
    format!(
        "{} of {:#x} ({})",
        e.dataset.name(),
        e.owner,
        e.status.name()
    )
}

/// The bytes of `catalog.json`, in the document's field order, checked by reading them back.
pub fn render(updated: u64, moved_to: Option<&Moved>, entries: &[Entry]) -> Result<String> {
    let num = |n: Option<u64>| n.map_or("null".to_string(), |n| n.to_string());
    let mut s = String::new();
    writeln!(s, "{{\n  \"schema\": {SCHEMA},")?;
    writeln!(s, "  \"updated\": \"{}\",", format_time(updated))?;
    match moved_to {
        None => writeln!(s, "  \"movedTo\": null,")?,
        Some(m) => writeln!(
            s,
            "  \"movedTo\": {{ \"owner\": \"{:#x}\", \"topic\": {} }},",
            m.owner,
            json!(m.topic)
        )?,
    }
    writeln!(s, "  \"datasets\": [")?;
    for (i, e) in entries.iter().enumerate() {
        writeln!(s, "    {{")?;
        writeln!(
            s,
            "      \"dataset\": \"{}\", \"chain\": {},",
            e.dataset.name(),
            e.chain
        )?;
        writeln!(s, "      \"owner\": \"{:#x}\",", e.owner)?;
        writeln!(s, "      \"status\": \"{}\",", e.status.name())?;
        match &e.coverage {
            Coverage::Blocks { first, last } => {
                writeln!(s, "      \"first\": {first}, \"last\": {},", num(*last))?
            }
            Coverage::Periods { first } => writeln!(s, "      \"firstPeriod\": {first},")?,
            Coverage::State {
                base,
                last,
                accounts,
                storage,
            } => {
                writeln!(s, "      \"base\": {base}, \"last\": {},", num(*last))?;
                writeln!(
                    s,
                    "      \"versions\": {{ \"accounts\": {accounts}, \"storage\": {storage} }},"
                )?
            }
            Coverage::Newest => {}
        }
        let mut tail = vec![format!("\"kinds\": {}", json!(e.kinds))];
        if e.rolling {
            tail.push("\"rolling\": true".into());
        }
        if let Some(day) = e.paid_until {
            tail.push(format!("\"paidUntil\": \"{}\"", format_day(day)));
        }
        if !e.batches.is_empty() {
            let ids: Vec<String> = e.batches.iter().map(alloy::hex::encode).collect();
            tail.push(format!("\"batches\": {}", json!(ids)));
        }
        writeln!(s, "      {}", tail.join(",\n      "))?;
        writeln!(s, "    }}{}", if i + 1 < entries.len() { "," } else { "" })?;
    }
    writeln!(s, "  ]\n}}")?;
    let back = format::parse(s.as_bytes())?;
    let want = Catalog {
        updated,
        moved_to: moved_to.cloned(),
        entries: entries.to_vec(),
        skipped: vec![],
    };
    ensure!(
        back == want,
        "the catalog does not read back as it was made"
    );
    Ok(s)
}
