//! `cake bake`: slice branches generated from the one wip commit.

use std::path::Path;
use std::process::Command;

use cake_core::bake::{apply, bake};
use cake_core::cut::Cut;
use cake_core::lock::ice;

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

/// main: README; wip: ONE commit adding a.rs, b.rs and notes.md (the fridge's).
fn repo() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    out(p, &["init", "-q", "-b", "main"]);
    out(p, &["config", "user.email", "me@x"]);
    out(p, &["config", "user.name", "me"]);
    std::fs::write(p.join("README"), "r\n").unwrap();
    out(p, &["add", "-A"]);
    out(p, &["commit", "-qm", "base"]);
    out(p, &["checkout", "-qb", "wip"]);
    for (f, t) in [("a.rs", "a\n"), ("b.rs", "b\n"), ("notes.md", "n\n")] {
        std::fs::write(p.join(f), t).unwrap();
    }
    out(p, &["add", "-A"]);
    out(p, &["commit", "-qm", "wip: everything"]);
    d
}

const PLAN: &str = "[meta]\nbase = 'main'\nhead_prefix = 'pr/'\n\
    [[slice]]\nid = '01-a'\ntitle = 'feat(a): a'\nprose = \"## Why\\nbecause a.\"\ntake = ['a.rs']\n\
    [[slice]]\nid = '02-b'\ntitle = 'feat(b): b'\ntake = ['b.rs']\n\
    [fridge]\ntake = ['notes.md']\n";

fn baked(p: &Path, plan: &str) -> Vec<cake_core::bake::Baked> {
    let cut = Cut::parse(plan).unwrap();
    let lock = ice(p, "main", "wip", plan, &cut).unwrap();
    bake(p, "main", "wip", &cut, &lock, |id| format!("pr/{id}")).unwrap()
}

#[test]
fn each_slice_is_one_described_commit_stacked_from_main_and_the_wip_is_untouched() {
    let d = repo();
    let p = d.path();
    let wip = out(p, &["rev-parse", "wip"]);
    let b = baked(p, PLAN);
    assert_eq!(b.len(), 2);
    assert_eq!(b[0].parent, out(p, &["rev-parse", "main"]));
    assert_eq!(b[1].parent, b[0].commit);
    assert_eq!(
        out(p, &["log", "-1", "--format=%B", &b[0].commit]),
        "feat(a): a\n\n## Why\nbecause a."
    );
    assert_eq!(
        out(p, &["log", "-1", "--format=%B", &b[1].commit]),
        "feat(b): b"
    );
    // the wip's author and dates
    assert_eq!(
        out(
            p,
            &[
                "log",
                "-1",
                "--format=%an %ae %ad %cn %ce %cd",
                &b[1].commit
            ]
        ),
        out(p, &["log", "-1", "--format=%an %ae %ad %cn %ce %cd", "wip"])
    );
    // what each slice adds; the top plus the fridge is the wip
    assert_eq!(
        out(p, &["diff", "--name-only", &b[0].parent, &b[0].commit]),
        "a.rs"
    );
    assert_eq!(
        out(p, &["diff", "--name-only", &b[1].commit, "wip"]),
        "notes.md"
    );
    // a dry run writes no branch; apply writes local branches only; the wip never moves
    assert!(b.iter().all(|x| x.state() == "new"));
    assert!(out(p, &["branch", "--list", "pr/*"]).is_empty());
    apply(p, &b).unwrap();
    assert_eq!(out(p, &["rev-parse", "pr/02-b"]), b[1].commit);
    assert_eq!(out(p, &["rev-parse", "wip"]), wip);
}

#[test]
fn baking_again_is_the_same_commits_and_a_branch_moves_only_when_its_slice_or_one_below_changed() {
    let d = repo();
    let p = d.path();
    let first = baked(p, PLAN);
    apply(p, &first).unwrap();
    let again = baked(p, PLAN);
    assert_eq!(
        again.iter().map(|b| &b.commit).collect::<Vec<_>>(),
        first.iter().map(|b| &b.commit).collect::<Vec<_>>()
    );
    assert!(again.iter().all(|b| b.state() == "same"));
    // only the top slice's prose changes: only its branch moves
    let changed = baked(
        p,
        &PLAN.replace(
            "title = 'feat(b): b'",
            "title = 'feat(b): b'\nprose = 'now with prose'",
        ),
    );
    let states: Vec<&str> = changed.iter().map(|b| b.state()).collect();
    assert_eq!(states, ["same", "moves"]);
}

#[test]
fn a_plan_that_is_not_one_chain_is_refused() {
    let d = repo();
    let p = d.path();
    let plan = PLAN.replace("id = '02-b'", "id = '02-b'\nbase = 'main'");
    let cut = Cut::parse(&plan).unwrap();
    let lock = ice(p, "main", "wip", &plan, &cut).unwrap();
    let e = bake(p, "main", "wip", &cut, &lock, |id| id.to_string()).unwrap_err();
    assert!(
        e.to_string()
            .contains("stacks every slice on the one before"),
        "{e}"
    );
}
