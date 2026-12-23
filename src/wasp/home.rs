//! Wasp's home page (`GET /`): the batches it manages, read only, and a link to the newest
//! webapp release (ethOnSwarm) it holds. A browser gets the page, any
//! other client the line Bee answers there. The page is built here whole: no script, no form,
//! nothing loaded from elsewhere, and links relative to it, so that it also works behind a proxy
//! serving Wasp below a path prefix.

use std::fmt::Write;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use alloy::hex;
use alloy::primitives::B256;
use anyhow::{Context, Result};
use axum::extract::State;
use axum::http::{HeaderMap, header};
use axum::response::{Html, IntoResponse, Response};

use super::batches::Summary;
use super::{BEE_VERSION, Shared, StoreSource};
use crate::stamps::group;
use crate::swarm::bzz::{self, Feed, WithChunk};
use crate::swarm::file::ChunkSource;

/// The most expired batches the page lists: a store keeps every batch it ever sold.
const EXPIRED_SHOWN: usize = 100;

/// Labels are what any buyer sent, so besides the escaping nothing on the page may run or load.
const POLICY: &str = "default-src 'none'; style-src 'unsafe-inline'; img-src data:; \
                      base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

/// The largest `index.html` read for the webapp's version.
const MAX_INDEX: u64 = 4 << 20;

const STYLE: &str = include_str!("home.css");

/// `GET /`.
pub async fn home(State(app): State<Shared>, headers: HeaderMap) -> Response {
    let html = headers
        .get_all(header::ACCEPT)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .any(|v| v.to_ascii_lowercase().contains("text/html"));
    if !html {
        return ([(header::VARY, "Accept")], "Ethereum Swarm Bee\n").into_response();
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let store = StoreSource(app.store.clone());
    let mut lines = String::new();
    for feed in &app.webapp_feeds {
        let webapp = webapp(&store, *feed).await.unwrap_or_else(|e| {
            tracing::warn!("the webapp at feed manifest {feed}: {e:#}");
            Webapp::Unreadable
        });
        let _ = writeln!(lines, "<p>{}</p>", webapp_line(&webapp, feed));
    }
    let page = page(&lines, &app.batches.summaries(), app.chain_id, now);
    (
        [
            (header::VARY, "Accept"),
            (header::CACHE_CONTROL, "no-store"),
            (header::CONTENT_SECURITY_POLICY, POLICY),
        ],
        Html(page),
    )
        .into_response()
}

/// What the store holds of the webapp's feed.
enum Webapp {
    /// No feed manifest, or no update.
    None,
    /// The newest update, whose `index.html` is there, and the version that names, if any.
    Release { index: u64, version: Option<String> },
    /// Something of it is missing or damaged: `/bzz` would not serve it either.
    Unreadable,
}

/// The newest release of the feed `manifest`, resolved as `/bzz/{manifest}/` does.
async fn webapp(store: &StoreSource, manifest: B256) -> Result<Webapp> {
    use bzz::ChunkProbe;
    if store.chunk_if_any(manifest).await?.is_none() {
        return Ok(Webapp::None);
    }
    let meta = bzz::root_metadata(store, manifest).await?;
    let feed = Feed::from_metadata(&meta)?.context("not a feed manifest")?;
    let Some((index, wire)) = feed.latest(store, None).await? else {
        return Ok(Webapp::None);
    };
    let update = bzz::wrapped(&feed, index, &wire)?;
    let src = WithChunk {
        inner: store.clone(),
        extra: update.chunk.map(|c| (update.address, Arc::new(c))),
    };
    let html = index_document(&src, update.address)
        .await
        .with_context(|| format!("update {index}"))?;
    Ok(Webapp::Release {
        index,
        version: release_version(&String::from_utf8_lossy(&html)),
    })
}

async fn index_document<S: ChunkSource>(src: &S, site: B256) -> Result<Vec<u8>> {
    let meta = bzz::root_metadata(src, site).await?;
    let name = meta
        .get("website-index-document")
        .context("no index document")?;
    let (file, _) = bzz::lookup_file(src, site, name.as_bytes())
        .await?
        .context("the index document is not in the manifest")?;
    bzz::read_file(src, file, MAX_INDEX).await
}

/// The version (`x.y.z`) `explorer/build.sh` wrote into the page's `e2s-release`; a build
/// without one has none.
fn release_version(html: &str) -> Option<String> {
    let (_, rest) = html.split_once("id=\"e2s-release\">")?;
    let (json, _) = rest.split_once("</script>")?;
    let release: serde_json::Value = serde_json::from_str(json).ok()?;
    let version = release["version"].as_str()?;
    let parts: Vec<&str> = version.split('.').collect();
    let number = |p: &&str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    (parts.len() == 3 && parts.iter().all(number)).then(|| version.to_owned())
}

/// The page's line on one feed of the webapp. The link names the feed, so it goes on leading to the
/// newest release.
fn webapp_line(webapp: &Webapp, manifest: &B256) -> String {
    let id = hex::encode(manifest);
    let feed = format!("feed <code>{}…</code>", &id[..8]);
    match webapp {
        Webapp::None => format!("ethOnSwarm: this Wasp holds no release of {feed}."),
        Webapp::Unreadable => format!(
            "ethOnSwarm: the newest release this Wasp holds of {feed} cannot be read (see its log)."
        ),
        Webapp::Release { index, version } => {
            let version = version.as_ref().map_or_else(
                || "a build without a version".into(),
                |v| format!("version {v}"),
            );
            format!(
                "<a href=\"bzz/{id}/\">Open ethOnSwarm</a>: {version}, update {index}, the newest \
                 this Wasp holds of {feed}."
            )
        }
    }
}

/// `webapp` is HTML, a paragraph for each feed ([`webapp_line`]).
fn page(webapp: &str, batches: &[Summary], chain_id: u64, now: u64) -> String {
    let (expired, live): (Vec<&Summary>, Vec<&Summary>) = batches.iter().partition(|b| b.expired);
    let mut out = format!(
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
         <title>Wasp: postage batches</title>\n<link rel=\"icon\" href=\"data:,\">\n\
         <style>\n{STYLE}</style>\n</head>\n<body>\n<header>\n<h1>Wasp</h1>\n\
         <p>A fake Bee node for tests, version {BEE_VERSION}, chain {chain_id}. \
         As of {} UTC.</p>\n{webapp}</header>\n<main>\n<h2>Postage batches ({})</h2>\n",
        utc(now),
        live.len()
    );
    if live.is_empty() {
        out.push_str("<p>No live batches. Uploads need one.</p>\n");
    } else {
        table(&mut out, live.into_iter(), now);
    }
    if !expired.is_empty() {
        let _ = writeln!(
            out,
            "<details>\n<summary>Expired ({})</summary>",
            expired.len()
        );
        if expired.len() > EXPIRED_SHOWN {
            let _ = writeln!(out, "<p>The {EXPIRED_SHOWN} bought last.</p>");
        }
        table(&mut out, expired.into_iter().rev().take(EXPIRED_SHOWN), now);
        out.push_str("</details>\n");
    }
    out.push_str("</main>\n</body>\n</html>\n");
    out
}

fn table<'a>(out: &mut String, batches: impl Iterator<Item = &'a Summary>, now: u64) {
    out.push_str(
        "<div class=\"scroll\" tabindex=\"0\" role=\"region\" aria-label=\"Batches\">\n<table>\n\
         <thead><tr><th>Batch</th><th>State</th><th>Depth</th><th>Fullest bucket</th>\
         <th>Chunks stamped</th><th>Bought (UTC)</th><th>Expires (UTC)</th></tr></thead>\n<tbody>\n",
    );
    for b in batches {
        row(out, b, now);
    }
    out.push_str("</tbody>\n</table>\n</div>\n");
}

fn row(out: &mut String, b: &Summary, now: u64) {
    let id = hex::encode(b.id);
    let label = if b.label.trim().is_empty() {
        "<span class=\"none\">no label</span>".to_string()
    } else {
        format!("<bdi>{}</bdi>", escape(&b.label))
    };
    // An expired batch is a 404 there.
    let id = if b.expired {
        format!("<code>{id}</code>")
    } else {
        format!("<a href=\"stamps/{id}\"><code>{id}</code></a>")
    };
    let full = b.fullest >= b.capacity;
    let (class, state) = match (b.expired, b.usable) {
        (true, _) => ("none", "expired"),
        (false, false) => ("warn", "not usable yet"),
        (false, true) if full && b.immutable => ("warn", "bucket full"),
        (false, true) => ("ok", "usable"),
    };
    let kind = if b.immutable { "immutable" } else { "mutable" };
    let left = match (b.expired, b.expires_unix) {
        (true, _) => String::new(),
        (false, at) => format!("<small>in {}</small>", duration(at.saturating_sub(now))),
    };
    let _ = writeln!(
        out,
        "<tr><td><strong>{label}</strong>{id}</td>\
         <td><span class=\"{class}\">{state}</span><small>{kind}</small></td>\
         <td class=\"n\">{}</td>\
         <td class=\"n\">{}<small>{} of {}</small></td>\
         <td class=\"n\">{}<small>of {} at most</small></td>\
         <td class=\"n\">{}</td><td class=\"n\">{}{left}</td></tr>",
        b.depth,
        percent(b.fullest, b.capacity),
        group(b.fullest.into()),
        group(b.capacity.into()),
        group(b.stamped),
        group(1 << b.depth),
        utc(b.bought_unix),
        utc(b.expires_unix),
    );
}

/// Text for HTML content and quoted attributes.
fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// A share with one decimal, rounded down, so that 100% is a full bucket only, and anything
/// above none is not 0%.
fn percent(part: u32, whole: u32) -> String {
    let tenths = u64::from(part) * 1000 / u64::from(whole);
    if part > 0 && tenths == 0 {
        return "&lt;0.1%".into();
    }
    format!("{}.{}%", tenths / 10, tenths % 10)
}

/// Seconds in their largest whole unit.
fn duration(secs: u64) -> String {
    let (n, unit) = match secs {
        0..120 => (secs, "second"),
        120..7_200 => (secs / 60, "minute"),
        7_200..172_800 => (secs / 3_600, "hour"),
        _ => (secs / 86_400, "day"),
    };
    format!("{} {unit}{}", group(n), if n == 1 { "" } else { "s" })
}

/// A Unix time as `YYYY-MM-DD HH:MM`; one after the year 9999 as `after 9999`.
fn utc(unix: u64) -> String {
    if unix >= 253_402_300_800 {
        return "after 9999".into();
    }
    // Howard Hinnant's civil_from_days, for days since 1970: years start in March, in eras of
    // 400 years (146,097 days).
    let z = unix / 86_400 + 719_468;
    let (era, doe) = (z / 146_097, z % 146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    let (hour, minute) = (unix % 86_400 / 3_600, unix % 3_600 / 60);
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy::primitives::B256;

    fn batch(label: &str) -> Summary {
        Summary {
            id: B256::repeat_byte(0xab),
            label: label.into(),
            depth: 20,
            immutable: true,
            usable: true,
            expired: false,
            fullest: 4,
            capacity: 16,
            stamped: 1_234_567,
            bought_unix: 1_000_000_000,
            expires_unix: 1_000_864_000,
        }
    }

    #[test]
    fn numbers_and_times() {
        assert_eq!(utc(0), "1970-01-01 00:00");
        assert_eq!(utc(951_782_400), "2000-02-29 00:00");
        assert_eq!(utc(1_000_000_000), "2001-09-09 01:46");
        assert_eq!(utc(4_107_542_399), "2100-02-28 23:59");
        assert_eq!(utc(4_107_542_400), "2100-03-01 00:00");
        assert_eq!(utc(253_402_300_799), "9999-12-31 23:59");
        assert_eq!(utc(u64::MAX), "after 9999");
        assert_eq!(percent(0, 16), "0.0%");
        assert_eq!(percent(1, 16_384), "&lt;0.1%");
        assert_eq!(percent(16_383, 16_384), "99.9%");
        assert_eq!(percent(16, 16), "100.0%");
        assert_eq!(duration(1), "1 second");
        assert_eq!(duration(3_600), "60 minutes");
        assert_eq!(duration(172_800), "2 days");
    }

    #[test]
    fn the_version_is_a_version() {
        let version = |json: &str| {
            release_version(&format!(
                "<script type=\"application/json\" id=\"e2s-release\">{json}</script>"
            ))
        };
        assert_eq!(version(r#"{"version":"0.12.3"}"#).unwrap(), "0.12.3");
        for none in [
            "",
            "null",
            r#"{"version":null}"#,
            r#"{"version":"1.2"}"#,
            r#"{"version":"1..2"}"#,
            r#"{"version":"1.2.<b>"}"#,
        ] {
            assert_eq!(version(none), None, "{none}");
        }
        assert_eq!(release_version("<html></html>"), None);
        // The page the webapp is built from has the element where it is looked for.
        assert!(include_str!("../../explorer/index.html").contains("id=\"e2s-release\">"));
    }

    #[test]
    fn a_label_cannot_add_markup() {
        let html = page("", &[batch("<script>alert(\"1\")</script>&'")], 1337, 0);
        assert!(!html.contains("<script"), "{html}");
        assert!(
            html.contains("&lt;script&gt;alert(&quot;1&quot;)&lt;/script&gt;&amp;&#39;"),
            "{html}"
        );
    }

    #[test]
    fn states_and_expired_batches() {
        let html = page("", &[], 1337, 0);
        assert!(html.contains("Postage batches (0)") && html.contains("No live batches"));
        assert!(!html.contains("Expired"));

        let html = page("", &[batch("a")], 1337, 1_000_000_000);
        for want in ["25.0%", "4 of 16", "1,234,567", "in 10 days", ">usable<"] {
            assert!(html.contains(want), "{want}: {html}");
        }
        let full = |immutable| Summary {
            fullest: 16,
            immutable,
            ..batch("f")
        };
        assert!(page("", &[full(true)], 1337, 0).contains("bucket full"));
        // A mutable batch goes on taking chunks.
        assert!(page("", &[full(false)], 1337, 0).contains(">usable<"));
        let waiting = Summary {
            usable: false,
            ..batch("w")
        };
        assert!(page("", &[waiting], 1337, 0).contains("not usable yet"));

        // The expired ones: newest first, the oldest left out, not linked.
        let old: Vec<Summary> = (0..=EXPIRED_SHOWN)
            .map(|i| Summary {
                expired: true,
                ..batch(&format!("old-{i}."))
            })
            .collect();
        let html = page("", &old, 1337, 2_000_000_000);
        assert!(html.contains("Postage batches (0)") && html.contains("Expired (101)"));
        assert!(!html.contains("old-0.") && !html.contains("href=\"stamps/"));
        assert!(html.find("old-100.").unwrap() < html.find("old-1.").unwrap());
    }
}
