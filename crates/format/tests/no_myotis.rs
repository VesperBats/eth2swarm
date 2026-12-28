//! The dependency order between the two repositories: this crate, then Myotis's readers,
//! then the `ethswarm` tool. If this crate came to depend on Myotis, or on a crate of this
//! workspace that does, the order would be a circle. So it depends on crates.io only:
//! nothing by path and nothing from git, whatever it is called, and no `myotis*` or
//! `ethswarm*` package from there either.

use std::collections::BTreeSet;

struct Package<'a> {
    name: &'a str,
    version: &'a str,
    /// `None` for a package by path (this workspace's own, or a local checkout).
    source: Option<&'a str>,
    /// `name`, or `name version` where the lock holds several versions.
    deps: Vec<&'a str>,
}

fn packages(lock: &str) -> Vec<Package<'_>> {
    lock.split("[[package]]")
        .skip(1)
        .map(|p| {
            let get = |key: &str| {
                p.lines().find_map(|l| {
                    l.strip_prefix(key)?
                        .strip_prefix(" = \"")?
                        .strip_suffix('"')
                })
            };
            Package {
                name: get("name").expect("a package has a name"),
                version: get("version").expect("a package has a version"),
                source: get("source"),
                deps: p
                    .lines()
                    .skip_while(|l| *l != "dependencies = [")
                    .skip(1)
                    .take_while(|l| *l != "]")
                    .map(|l| l.trim().trim_end_matches(',').trim_matches('"'))
                    .collect(),
            }
        })
        .collect()
}

const CRATES_IO: &str = "registry+https://github.com/rust-lang/crates.io-index";

/// What this workspace's package `root` reaches through Cargo.lock (dev and optional
/// dependencies too) that is not from crates.io, or is Myotis's or eth2swarm's by name.
fn refused(lock: &str, root: &str) -> Vec<String> {
    let all = packages(lock);
    // `name`, then the version and the `(source)` where the lock needs them to tell apart.
    let find = |dep: &str| {
        let words: Vec<&str> = dep.split(' ').collect();
        let source = words.get(2).map(|s| s.trim_matches(['(', ')']));
        let found: Vec<usize> = (0..all.len())
            .filter(|&i| {
                let p = &all[i];
                p.name == words[0]
                    && words.get(1).is_none_or(|v| *v == p.version)
                    // A git package's own source also ends in `#<commit>`.
                    && source.is_none_or(|s| p.source.is_some_and(|q| q.starts_with(s)))
            })
            .collect();
        assert!(!found.is_empty(), "{dep} is not in Cargo.lock");
        found
    };
    let start = (0..all.len())
        .find(|&i| all[i].name == root && all[i].source.is_none())
        .expect("the root is a package of this workspace");
    let mut seen = BTreeSet::new();
    let mut open = vec![start];
    while let Some(i) = open.pop() {
        if seen.insert(i) {
            open.extend(all[i].deps.iter().flat_map(|d| find(d)));
        }
    }
    seen.remove(&start);
    seen.into_iter()
        .map(|i| &all[i])
        .filter(|p| {
            p.source != Some(CRATES_IO)
                || p.name.starts_with("myotis")
                || p.name.starts_with("ethswarm")
        })
        .map(|p| format!("{} ({})", p.name, p.source.unwrap_or("by path")))
        .collect()
}

#[test]
fn the_format_depends_on_crates_io_only() {
    let lock = include_str!("../../../Cargo.lock");
    assert_eq!(refused(lock, "ethswarm-format"), Vec::<String>::new());
    // The check sees Myotis where it is: the tool verifies with its light client.
    assert!(
        refused(lock, "ethswarm")
            .iter()
            .any(|p| p.starts_with("myotis-consensus "))
    );
}

#[test]
fn a_package_from_git_by_path_or_of_myotis_is_found_below_another() {
    let lock = r#"
[[package]]
name = "base"
version = "0.1.0"
dependencies = [
 "between",
]

[[package]]
name = "base"
version = "0.1.0"
source = "git+https://github.com/VesperBats/eth2swarm?rev=00#00"

[[package]]
name = "between"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
dependencies = [
 "base 0.1.0 (git+https://github.com/VesperBats/eth2swarm?rev=00)",
 "checkout",
 "ethswarm-verify",
 "myotis-core",
 "renamed",
 "twice 0.1.0 (registry+https://github.com/rust-lang/crates.io-index)",
]

[[package]]
name = "checkout"
version = "0.1.0"

[[package]]
name = "ethswarm-verify"
version = "0.1.0"
source = "registry+https://github.com/rust-lang/crates.io-index"

[[package]]
name = "myotis-core"
version = "0.1.0"
source = "registry+https://github.com/rust-lang/crates.io-index"

[[package]]
name = "renamed"
version = "0.1.0"
source = "git+https://github.com/VesperBats/myotis?rev=00#00"

[[package]]
name = "twice"
version = "0.1.0"
source = "git+https://github.com/someone/twice?rev=00#00"

[[package]]
name = "twice"
version = "0.1.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
"#;
    assert_eq!(
        refused(lock, "base"),
        [
            "base (git+https://github.com/VesperBats/eth2swarm?rev=00#00)".to_string(),
            "checkout (by path)".to_string(),
            format!("ethswarm-verify ({CRATES_IO})"),
            format!("myotis-core ({CRATES_IO})"),
            "renamed (git+https://github.com/VesperBats/myotis?rev=00#00)".to_string(),
        ]
    );
}
