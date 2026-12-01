//! The PR body derived from the repo: prose from the slice's commits, the stack and files from the
//! cut, the tests from the slice's added lines, the claims from the plan.

use std::path::Path;
use std::process::Command;

use cake_git::LibgitVcs;
use cake_core::cut::Cut;
use cake_core::derive::{Place, body, facts, title};
use cake_core::lock::ice;

fn git(d: &Path, a: &[&str]) {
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
}

fn commit(d: &Path, files: &[(&str, &str)], msg: &str) {
    for (p, t) in files {
        std::fs::write(d.join(p), t).unwrap();
    }
    git(d, &["add", "-A"]);
    git(d, &["commit", "-qm", msg]);
}

const A: &str = "pub fn a() -> u8 { 1 }\n\n#[test]\nfn a_is_one() {\n    assert_eq!(a(), 1);\n}\n";
const PLAN: &str = "[meta]\nbase = 'main'\n\
    [[slice]]\nid = 'pr/a'\ntitle = 'plan title a'\nproves = ['a is one → a_is_one']\ntake = ['a.rs']\n\
    [[slice]]\nid = 'pr/b'\ntitle = 'plan title b'\ntake = ['b.rs']\n\
    [fridge]\ntake = []\n";

/// main: README; wip: either one commit per change (`split`) or one squash commit.
fn repo(split: bool) -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    git(p, &["init", "-q", "-b", "main"]);
    git(p, &["config", "user.email", "t@t"]);
    git(p, &["config", "user.name", "t"]);
    commit(p, &[("README", "r\n")], "base");
    git(p, &["checkout", "-qb", "wip"]);
    if split {
        commit(
            p,
            &[("a.rs", A)],
            "feat(a): a is one\n\nWhy: callers need a one.",
        );
        commit(p, &[("b.rs", "b\n")], "fix(b): add b\n\nb was missing.");
        commit(p, &[("b.rs", "b\nb2\n")], "fix(b): a second line");
    } else {
        commit(p, &[("a.rs", A), ("b.rs", "b\nb2\n")], "wip: everything");
    }
    d
}

fn derived(d: &Path) -> Vec<(String, String)> {
    let cut = Cut::parse(PLAN).unwrap();
    let lock = ice(&LibgitVcs::at(d), "main", "wip", PLAN, &cut).unwrap();
    let steps: Vec<(String, String)> = lock
        .steps
        .iter()
        .map(|s| (s.owner.clone(), s.tree.clone()))
        .collect();
    let fs = facts(&LibgitVcs::at(d), "main", "wip", &steps).unwrap();
    assert_eq!(fs.len(), 2, "the fridge has no PR");
    let places = [
        Place {
            n: 1,
            m: 2,
            into: "main".into(),
            above: Some("cake/pr/b".into()),
        },
        Place {
            n: 2,
            m: 2,
            into: "cake/pr/a".into(),
            above: None,
        },
    ];
    fs.iter()
        .zip(&places)
        .zip(&cut.slices)
        .map(|((f, pl), s)| (title(f, &s.title), body(f, pl, &s.proves)))
        .collect()
}

#[test]
fn a_split_wip_gives_each_slice_its_commits_prose_stack_files_tests_and_claims() {
    let d = repo(true);
    let got = derived(d.path());
    let (ta, ba) = &got[0];
    assert_eq!(ta, "feat(a): a is one", "the lead commit's subject");
    assert!(ba.starts_with("Why: callers need a one.\n"), "{ba}");
    assert!(
        ba.contains("## Stack\n\n1 of 2 · into `main` · under `cake/pr/b`\n"),
        "{ba}"
    );
    assert!(ba.contains("1 file(s), +6 −0"), "{ba}");
    assert!(ba.contains("| `a.rs` | 6 | 0 |"), "{ba}");
    assert!(ba.contains("- `a_is_one` (`a.rs`)"), "{ba}");
    assert!(ba.contains("## Proves\n\n- a is one → a_is_one\n"), "{ba}");
    let (tb, bb) = &got[1];
    assert_eq!(tb, "fix(b): add b");
    // two commits: each under its subject
    assert!(
        bb.starts_with("### fix(b): add b\n\nb was missing.\n\n### fix(b): a second line\n"),
        "{bb}"
    );
    assert!(bb.contains("2 of 2 · into `cake/pr/a`\n"), "{bb}");
    assert!(bb.contains("No test functions added."));
    assert!(!bb.contains("## Proves"));
}

#[test]
fn a_squashed_wip_has_no_prose_and_says_so_instead_of_inventing_it() {
    let d = repo(false);
    let got = derived(d.path());
    let (ta, ba) = &got[0];
    assert_eq!(
        ta, "plan title a",
        "no commit is only this slice's: the plan's title"
    );
    assert!(
        ba.starts_with("_No commit in the wip changes only this slice's files"),
        "{ba}"
    );
    // the rest is derived all the same
    assert!(ba.contains("- `a_is_one` (`a.rs`)"));
    assert!(ba.contains("| `a.rs` | 6 | 0 |"));
}

#[test]
fn the_same_repo_derives_the_same_body() {
    let d = repo(true);
    assert_eq!(derived(d.path()), derived(d.path()));
}

#[test]
fn a_wip_commit_is_never_prose_and_fridge_files_do_not_decide_ownership() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    git(p, &["init", "-q", "-b", "main"]);
    git(p, &["config", "user.email", "t@t"]);
    git(p, &["config", "user.name", "t"]);
    commit(p, &[("README", "r\n")], "base");
    git(p, &["checkout", "-qb", "wip"]);
    // a.rs and a fridge file in one commit: still pr/a's; a wip: commit is not prose
    commit(
        p,
        &[("a.rs", A), ("notes.md", "n\n")],
        "feat(a): a is one\n\nWhy: callers need a one.",
    );
    commit(p, &[("b.rs", "b\nb2\n")], "wip: b, squashed");
    let plan = PLAN.replace("[fridge]\ntake = []", "[fridge]\ntake = ['notes.md']");
    let cut = Cut::parse(&plan).unwrap();
    let lock = ice(&LibgitVcs::at(p), "main", "wip", &plan, &cut).unwrap();
    let steps: Vec<(String, String)> = lock
        .steps
        .iter()
        .map(|s| (s.owner.clone(), s.tree.clone()))
        .collect();
    let fs = facts(&LibgitVcs::at(p), "main", "wip", &steps).unwrap();
    assert_eq!(fs[0].commits.len(), 1);
    assert_eq!(fs[0].commits[0].subject, "feat(a): a is one");
    assert!(fs[1].commits.is_empty(), "{:?}", fs[1].commits);
    assert_eq!(title(&fs[1], "plan title b"), "plan title b");
}
