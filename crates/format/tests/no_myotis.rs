//! The dependency order between the two repositories: this crate, then Myotis's readers,
//! then the `ethswarm` tool. If this crate came to depend on Myotis, or on a crate of this
//! workspace that does, the order would be a circle.

use std::collections::{BTreeMap, BTreeSet};

/// `name = "…"` or a dependency entry (`"name"`, `"name version"`): its crate name.
fn name(s: &str) -> &str {
    let s = s.trim().trim_end_matches(',').trim_matches('"');
    s.split(' ').next().unwrap()
}

/// Every crate `root` reaches through Cargo.lock (dev and optional dependencies too), by
/// name: versions of one crate are taken together, which can only find more.
fn reached(lock: &str, root: &str) -> BTreeSet<String> {
    let mut deps: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for package in lock.split("[[package]]").skip(1) {
        let mut lines = package.lines();
        let this = lines
            .find_map(|l| l.strip_prefix("name = "))
            .map(name)
            .expect("a package has a name");
        let list = lines
            .skip_while(|l| *l != "dependencies = [")
            .skip(1)
            .take_while(|l| *l != "]")
            .map(name);
        deps.entry(this).or_default().extend(list);
    }
    assert!(deps.contains_key(root), "{root} is not in Cargo.lock");
    let mut seen = BTreeSet::new();
    let mut open = vec![root];
    while let Some(c) = open.pop() {
        if seen.insert(c.to_string()) {
            open.extend(deps.get(c).into_iter().flatten());
        }
    }
    seen
}

/// The packages Cargo.lock takes from a repository named myotis (or a fork named after it),
/// whatever the packages are called.
fn from_myotis(lock: &str) -> BTreeSet<&str> {
    lock.split("[[package]]")
        .skip(1)
        .filter(|p| {
            p.lines()
                .any(|l| l.starts_with("source = ") && l.to_lowercase().contains("/myotis"))
        })
        .filter_map(|p| p.lines().find_map(|l| l.strip_prefix("name = ")))
        .map(name)
        .collect()
}

/// What `root` reaches of Myotis, by name or by source, and of this workspace.
fn above(lock: &str, root: &str) -> Vec<String> {
    let myotis = from_myotis(lock);
    let mut all = reached(lock, root);
    all.remove(root);
    all.into_iter()
        .filter(|c| {
            c.starts_with("myotis") || c.starts_with("ethswarm") || myotis.contains(c.as_str())
        })
        .collect()
}

#[test]
fn the_format_does_not_depend_on_myotis() {
    let lock = include_str!("../../../Cargo.lock");
    assert_eq!(above(lock, "ethswarm-format"), Vec::<String>::new());
    // The check sees Myotis where it is: the tool verifies with its light client.
    assert!(
        above(lock, "ethswarm")
            .iter()
            .any(|c| c.starts_with("myotis"))
    );
    assert!(from_myotis(lock).contains("myotis-consensus"));
}

#[test]
fn a_myotis_package_under_another_name_is_found() {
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
 "renamed 0.1.0",
]

[[package]]
name = "renamed"
version = "0.1.0"
source = "git+https://github.com/VesperBats/myotis?rev=00#00"
"#;
    assert_eq!(above(lock, "base"), ["renamed"]);
}
