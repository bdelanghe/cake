//! `reparent_onto`: after the slice below landed as a squash, the next slice's commit again on the
//! trunk, so GitHub does not merge it against the pre-squash base (home #895, 2026-10-29).

use std::path::Path;
use std::process::Command;

use cake_git::LibgitVcs;
use cake_core::tree::reparent_onto;

fn out(d: &Path, a: &[&str]) -> String {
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
    String::from_utf8(o.stdout).unwrap().trim().to_string()
}

fn commit(p: &Path, text: &str, msg: &str) {
    std::fs::write(p.join("map.ts"), text).unwrap();
    out(p, &["add", "-A"]);
    out(p, &["commit", "-qm", msg]);
}

/// main: v0. stack: s1 (v1) then s2 (v2), both editing the same line. main then gets s1 squashed.
fn repo() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    out(p, &["init", "-q", "-b", "main"]);
    out(p, &["config", "user.email", "me@x"]);
    out(p, &["config", "user.name", "me"]);
    commit(p, "sha = v0\n", "base");
    out(p, &["checkout", "-qb", "stack"]);
    commit(p, "sha = v1\n", "s1");
    commit(p, "sha = v2\n", "s2\n\nwhy s2");
    out(p, &["checkout", "-q", "main"]);
    commit(p, "sha = v1\n", "s1 (#1)");
    d
}

#[test]
fn the_next_slice_is_put_on_the_squash_as_itself() {
    let d = repo();
    let p = d.path();
    // as GitHub sees it: the merge base is `base`, and both sides changed the one line
    assert!(
        Command::new("git")
            .arg("-C")
            .arg(p)
            .args(["merge-tree", "--write-tree", "main", "stack"])
            .output()
            .unwrap()
            .status
            .code()
            == Some(1)
    );
    let new = reparent_onto(&LibgitVcs::at(p), "main", "stack")
        .unwrap()
        .expect("re-parented");
    assert_eq!(
        out(p, &["rev-parse", &format!("{new}^")]),
        out(p, &["rev-parse", "main"])
    );
    assert_eq!(
        out(p, &["rev-parse", &format!("{new}^{{tree}}")]),
        out(p, &["rev-parse", "stack^{tree}"])
    );
    for f in ["%B", "%an <%ae> %aI", "%cn <%ce> %cI"] {
        let fmt = format!("--format={f}");
        assert_eq!(
            out(p, &["log", "-1", &fmt, &new]),
            out(p, &["log", "-1", &fmt, "stack"])
        );
    }
    // already there: nothing to do
    out(p, &["branch", "-f", "moved", &new]);
    assert_eq!(reparent_onto(&LibgitVcs::at(p), "main", "moved").unwrap(), None);
}

#[test]
fn a_trunk_that_moved_on_elsewhere_gets_the_change_replayed() {
    let d = repo();
    let p = d.path();
    std::fs::write(p.join("other"), "x\n").unwrap();
    out(p, &["add", "-A"]);
    out(p, &["commit", "-qm", "another plan landed"]);
    let new = reparent_onto(&LibgitVcs::at(p), "main", "stack")
        .unwrap()
        .expect("replayed");
    assert_eq!(
        out(p, &["rev-parse", &format!("{new}^")]),
        out(p, &["rev-parse", "main"])
    );
    assert_eq!(out(p, &["show", &format!("{new}:map.ts")]), "sha = v2");
    assert_eq!(out(p, &["show", &format!("{new}:other")]), "x");
}

#[test]
fn a_trunk_that_conflicts_is_the_authors_rebase() {
    let d = repo();
    let p = d.path();
    commit(p, "sha = v9\n", "someone else edited the line");
    assert_eq!(reparent_onto(&LibgitVcs::at(p), "main", "stack").unwrap(), None);
}

#[test]
fn conflict_markers_are_found_outside_markdown_only() {
    let d = repo();
    let p = d.path();
    std::fs::write(
        p.join("x.txt"),
        "a\n<<<<<<< 3a1fecb\nb\n=======\nc\n>>>>>>> dada1d8\n",
    )
    .unwrap();
    std::fs::write(p.join("notes.md"), "=======\n").unwrap();
    out(p, &["add", "-A"]);
    out(p, &["commit", "-qm", "a bad replay"]);
    let hits = cake_core::tree::conflict_markers(&LibgitVcs::at(p), "main~1", "main").unwrap();
    assert_eq!(hits.len(), 3, "{hits:?}");
    assert!(hits.iter().all(|h| h.starts_with("x.txt: ")));
    assert!(
        cake_core::tree::conflict_markers(&LibgitVcs::at(p), "main~2", "main~1")
            .unwrap()
            .is_empty()
    );
}
