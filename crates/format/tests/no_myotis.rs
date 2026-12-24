//! The dependency order between the two repositories: this crate, then Myotis's readers,
//! then the `ethswarm` tool. If this crate came to depend on Myotis, or on a crate of this
//! workspace that does, the order would be a circle. So it depends on crates.io only:
//! nothing by path and nothing from git, whatever it is called.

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

/// The packages `root` reaches through Cargo.lock (dev and optional dependencies too) that
/// are not from crates.io.
fn not_from_crates_io(lock: &str, root: &str) -> Vec<String> {
    let all = packages(lock);
    let find = |dep: &str| {
        let mut words = dep.split(' ');
        let (name, version) = (words.next().unwrap(), words.next());
        let found: Vec<usize> = (0..all.len())
            .filter(|&i| all[i].name == name && version.is_none_or(|v| v == all[i].version))
            .collect();
        assert!(!found.is_empty(), "{dep} is not in Cargo.lock");
        found
    };
    let mut seen = BTreeSet::new();
    let mut open = find(root);
    let roots = open.clone();
    while let Some(i) = open.pop() {
        if seen.insert(i) {
            open.extend(all[i].deps.iter().flat_map(|d| find(d)));
        }
    }
    seen.into_iter()
        .filter(|i| !roots.contains(i))
        .map(|i| &all[i])
        .filter(|p| p.source != Some("registry+https://github.com/rust-lang/crates.io-index"))
        .map(|p| p.name.to_string())
        .collect()
}

#[test]
fn the_format_depends_on_crates_io_only() {
    let lock = include_str!("../../../Cargo.lock");
    assert_eq!(
        not_from_crates_io(lock, "ethswarm-format"),
        Vec::<String>::new()
    );
    // The check sees Myotis where it is: the tool verifies with its light client.
    assert!(not_from_crates_io(lock, "ethswarm").contains(&"myotis-consensus".to_string()));
}

#[test]
fn a_package_from_git_or_by_path_is_found_below_another() {
    let lock = r#"
[[package]]
name = "base"
version = "0.1.0"
dependencies = [
 "between",
]

[[package]]
name = "between"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
dependencies = [
 "checkout",
 "renamed 0.1.0",
]

[[package]]
name = "checkout"
version = "0.1.0"

[[package]]
name = "renamed"
version = "0.1.0"
source = "git+https://github.com/VesperBats/myotis?rev=00#00"

[[package]]
name = "renamed"
version = "0.2.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
"#;
    assert_eq!(not_from_crates_io(lock, "base"), ["checkout", "renamed"]);
}
