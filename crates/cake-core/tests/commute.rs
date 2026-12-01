//! Hunks of one base..wip diff commute: any subset, applied in any order onto the base, gives the
//! same tree (tree.rs applies them with `git apply --cached --unidiff-zero`, renumbering each hunk's
//! header for the hunks already applied: `patch_at`). That is why independent slices of one file
//! need no chain, and why ice's tree check holds whatever the plan order. Insertions (`-a,0`),
//! deletions (`+b,0`), changes, and hunks one line apart are all covered.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

use cake_git::LibgitVcs;
use cake_core::tree::{tree_of_owners, units};

fn git(d: &Path, a: &[&str]) -> String {
    let o = Command::new("git")
        .arg("-C")
        .arg(d)
        .args(a)
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "{a:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

fn lines(edit: &dyn Fn(usize) -> Option<&'static str>) -> String {
    (1..=20)
        .map(|i| match edit(i) {
            Some(x) => x.to_string(),
            None => format!("l{i}\n"),
        })
        .collect()
}

/// base: f.txt l1..l20. wip: an insertion after l2, l7 and l9 changed (one line apart: two -U0
/// hunks), l12 deleted, l18 changed.
fn repo() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    git(p, &["init", "-q", "-b", "main"]);
    git(p, &["config", "user.email", "t@t"]);
    git(p, &["config", "user.name", "t"]);
    std::fs::write(p.join("f.txt"), lines(&|_| None)).unwrap();
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "base"]);
    git(p, &["checkout", "-qb", "wip"]);
    std::fs::write(
        p.join("f.txt"),
        lines(&|i| match i {
            2 => Some("l2\nNEW\n"),
            7 => Some("L7\n"),
            9 => Some("L9\n"),
            12 => Some(""),
            18 => Some("L18\n"),
            _ => None,
        }),
    )
    .unwrap();
    git(p, &["commit", "-qam", "wip"]);
    d
}

fn blob(p: &Path, tree: &str) -> String {
    git(p, &["cat-file", "-p", &format!("{tree}:f.txt")]) + "\n"
}

#[test]
fn any_subset_of_one_files_hunks_applies_in_any_order() {
    let d = repo();
    let p = d.path();
    let us = units(&LibgitVcs::at(p), "main", "wip").unwrap();
    assert_eq!(
        us.len(),
        5,
        "five -U0 hunks: {:?}",
        us.iter().map(|u| &u.body).collect::<Vec<_>>()
    );
    // one owner per hunk
    let names: Vec<String> = (0..us.len()).map(|i| format!("h{i}")).collect();
    let owned: BTreeMap<String, Vec<usize>> = names
        .iter()
        .enumerate()
        .map(|(i, n)| (n.clone(), vec![i]))
        .collect();
    let tree = |order: &[usize]| {
        let os: Vec<&str> = order.iter().map(|&i| names[i].as_str()).collect();
        tree_of_owners(&LibgitVcs::at(p), "main", &us, &owned, &os).unwrap()
    };
    // every hunk, in every order of a few permutations: the wip's tree
    let wip_tree = git(p, &["rev-parse", "wip^{tree}"]);
    for order in [
        [0, 1, 2, 3, 4],
        [4, 3, 2, 1, 0],
        [2, 0, 4, 1, 3],
        [1, 3, 0, 4, 2],
    ] {
        assert_eq!(tree(&order), wip_tree, "order {order:?}");
    }
    // a subset, in either order, is the base plus exactly those hunks
    for (a, b) in [(0, 4), (1, 2), (2, 3), (0, 3)] {
        assert_eq!(tree(&[a, b]), tree(&[b, a]), "{a},{b}");
    }
    // each hunk alone does exactly its edit
    let alone = |i: usize| blob(p, &tree(&[i]));
    let expect = |edit: &dyn Fn(usize) -> Option<&'static str>| lines(edit);
    let want = [
        expect(&|i| (i == 2).then_some("l2\nNEW\n")),
        expect(&|i| (i == 7).then_some("L7\n")),
        expect(&|i| (i == 9).then_some("L9\n")),
        expect(&|i| (i == 12).then_some("")),
        expect(&|i| (i == 18).then_some("L18\n")),
    ];
    for (i, w) in want.iter().enumerate() {
        assert_eq!(&alone(i), w, "hunk {i} alone");
    }
    // the two hunks one line apart, without the insertion above them: still exact
    assert_eq!(
        blob(p, &tree(&[2, 1])),
        expect(&|i| match i {
            7 => Some("L7\n"),
            9 => Some("L9\n"),
            _ => None,
        })
    );
}
