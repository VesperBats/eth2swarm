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

#[test]
fn the_format_does_not_depend_on_myotis() {
    let lock = include_str!("../../../Cargo.lock");
    let above = |root| -> Vec<String> {
        let mut all = reached(lock, root);
        all.remove(root);
        all.into_iter()
            .filter(|c| c.starts_with("myotis") || c.starts_with("ethswarm"))
            .collect()
    };
    assert_eq!(above("ethswarm-format"), Vec::<String>::new());
    // The check sees Myotis where it is: the reader's light client.
    assert!(above("ethswarm-verify").contains(&"myotis-consensus".to_string()));
}
