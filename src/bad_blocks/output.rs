//! What a test build of the explorer needs to show the catalogue: its config, and a page that
//! links every case.

use std::fmt::Write as _;

use alloy::primitives::Address;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::Segment;
use super::cases::Expect;

/// A blocks1 segment of the config given: `last` is `None` for the live one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Own {
    pub owner: Address,
    pub first: u64,
    pub last: Option<u64>,
}

/// The blocks1 segments of `base`, oldest first, the last one live. `origin` reads the first
/// block of an owner whose segment does not say it.
pub(crate) async fn own_segments(
    base: &Value,
    origin: impl AsyncFn(Address) -> Result<u64>,
) -> Result<Vec<Own>> {
    ensure!(base["chain"] == 1, "the config is not for chain 1");
    let b = &base["owners"]["blocks1"];
    let one = std::slice::from_ref(b);
    let mut out = Vec::new();
    for g in b.as_array().map_or(one, Vec::as_slice) {
        let owner = g.as_str().or(g["owner"].as_str());
        let owner: Address = owner
            .context("the config names no blocks1 owner")?
            .parse()
            .context("the config's blocks1 owner")?;
        let first = match g["first"].as_u64() {
            Some(n) => n,
            None => origin(owner).await.context("the live blocks1's origin")?,
        };
        let last = g["last"].as_u64();
        out.push(Own { owner, first, last });
    }
    ensure!(
        out.last().is_some_and(|g| g.last.is_none()),
        "the config names no live blocks1"
    );
    Ok(out)
}

/// Those of `own` that reach above the catalogue, which ends at block `last`, as the config
/// writes them, none starting at or below it.
pub(crate) fn above(own: &[Own], last: u64) -> Vec<Value> {
    own.iter()
        .filter(|g| g.last.is_none_or(|end| end > last))
        .map(|g| {
            let mut s =
                json!({ "owner": format!("{:#x}", g.owner), "first": g.first.max(last + 1) });
            if let Some(end) = g.last {
                s["last"] = json!(end);
            }
            s
        })
        .collect()
}

/// `base` with blocks1 read from the catalogue's segments, then from those `above` it.
pub(crate) fn config(mut base: Value, segments: &[Segment], above: Vec<Value>) -> Result<String> {
    let mut list: Vec<Value> = segments
        .iter()
        .map(|s| json!({ "owner": format!("{:#x}", s.owner), "first": s.first, "last": s.last }))
        .collect();
    list.extend(above);
    base["owners"]["blocks1"] = json!(list);
    // A catalog feed would put the real owners back.
    if let Some(o) = base.as_object_mut() {
        o.remove("catalog");
    }
    base["release"] =
        json!("test build: a few blocks fail verification on purpose (ethswarm bad-blocks)");
    Ok(serde_json::to_string_pretty(&base)? + "\n")
}

/// The cases, for a script that opens each page.
pub(crate) fn json(segments: &[Segment]) -> Result<String> {
    let cases: Vec<Value> = segments
        .iter()
        .flat_map(|s| &s.cases)
        .map(|p| {
            json!({
                "case": p.case.id(),
                "block": p.block,
                "title": p.case.title(),
                "expect": match p.case.expect() {
                    Expect::Verifies => "verifies",
                    Expect::Refused(_) => "refused",
                    Expect::Missing => "missing",
                },
                "says": match p.case.expect() {
                    Expect::Refused(s) => s,
                    _ => "",
                },
            })
        })
        .collect();
    Ok(serde_json::to_string_pretty(&cases)? + "\n")
}

const STYLE: &str = "body{font:16px/1.5 system-ui,sans-serif;max-width:60rem;margin:2rem auto;\
padding:0 1rem;color:#1c1c1c;background:#fff}h1{font-size:1.6rem}table{border-collapse:collapse;\
width:100%}th,td{text-align:left;vertical-align:top;padding:.5rem .6rem;border-bottom:1px solid \
#ddd}td:first-child{white-space:nowrap}.refused{color:#b3261e}.verifies{color:#1b6e3c}\
.missing{color:#7a5900}@media(prefers-color-scheme:dark){body{color:#e6e6e6;background:#161616}\
th,td{border-color:#3a3a3a}a{color:#8ab4f8}.refused{color:#ff8a80}.verifies{color:#81c995}\
.missing{color:#fdd663}}";

/// The page of links, to be put beside the explorer's `index.html`.
pub(crate) fn html(segments: &[Segment]) -> String {
    let mut rows = String::new();
    // The control first: what a good block looks like.
    let mut all: Vec<_> = segments.iter().flat_map(|s| &s.cases).collect();
    all.sort_by_key(|p| (p.case != super::cases::Case::Control, p.block));
    for p in all {
        let (class, shows) = match p.case.expect() {
            Expect::Verifies => ("verifies", "The block, as usual"),
            Expect::Refused(_) => ("refused", "Verification failed"),
            Expect::Missing => (
                "missing",
                "Something went wrong: not published on Swarm (yet)",
            ),
        };
        // Every text is this module's own: nothing here needs escaping.
        writeln!(
            rows,
            "<tr id=\"{}\"><td><a href=\"./index.html#/block/{n}\">{n}</a></td>\
             <td><strong>{}</strong><br>{}</td><td class=\"{class}\">{shows}</td></tr>",
            p.case.id(),
            p.case.title(),
            p.case.what(),
            n = p.block,
        )
        .expect("writing to a string");
    }
    format!(
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
         <title>Blocks that fail verification</title>\n<style>{STYLE}</style>\n</head>\n<body>\n\
         <h1>Blocks that fail verification</h1>\n\
         <p>Copies of real blocks, each spoiled in one way, for testing the explorer by hand. \
         They are signed by test keys that only this build of the explorer reads.</p>\n\
         <table>\n<thead><tr><th>Block</th><th>What is wrong with it</th>\
         <th>What the explorer should show</th></tr></thead>\n<tbody>\n{rows}</tbody>\n</table>\n\
         </body>\n</html>\n"
    )
}
