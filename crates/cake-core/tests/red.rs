//! `cake red` (docs/qualifier.md, "Red"; docs/selectors.md, build step 2): what must become true is
//! recorded against the base, in a worktree of the base branch, and the `.qual` is committed alone
//! onto that branch. `--selector` writes a selector for the item at the location beside it, in the
//! same commit: empty at the base (red), it selects the code once the wip changes it. Nothing is
//! pushed. A stub stands in for the qualifier CLI.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use cake_core::red;
use cake_core::selector::{self, Lang, Selector};
use cake_core::tree::units;

fn git(d: &Path, a: &[&str]) -> String {
    let o = Command::new("git")
        .arg("-C")
        .arg(d)
        .args(["-c", "commit.gpgsign=false"])
        .args(a)
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "git {a:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

const LIB_BASE: &str = "pub fn keep() -> u32 {
    1
}

pub fn retry_budget(n: u32) -> u32 {
    n * 2
}

impl Budget {
    pub fn new() -> Self {
        Budget
    }
}
";

const LIB_WIP: &str = "pub fn keep() -> u32 {
    1
}

pub fn retry_budget(n: u32) -> u32 {
    let cap = 5;
    n.min(cap)
}

impl Budget {
    pub fn new() -> Self {
        Budget
    }
}
";

/// `main` has the base, `wip` (checked out) is one commit on it. cake red's own commit is made
/// with this repository's config, so it signs nothing.
fn lib_repo() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    git(p, &["init", "-q", "-b", "main"]);
    for (k, v) in [
        ("user.email", "me@x"),
        ("user.name", "me"),
        ("core.autocrlf", "false"),
        ("commit.gpgsign", "false"),
    ] {
        git(p, &["config", k, v]);
    }
    for (lib, msg) in [(LIB_BASE, "base"), (LIB_WIP, "wip")] {
        std::fs::create_dir_all(p.join("src")).unwrap();
        std::fs::write(p.join("src/lib.rs"), lib).unwrap();
        std::fs::write(p.join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
        git(p, &["add", "-A"]);
        git(p, &["commit", "-q", "-m", msg]);
        if msg == "base" {
            git(p, &["checkout", "-q", "-b", "wip"]);
        }
    }
    d
}

const ID: &str = "c0ffee0123456789abcdef0123456789abcdef0123456789abcdef0123456789";

/// Stands in for `qualifier record <kind> <loc> <msg> --format json`: logs its arguments, appends a
/// record to the `.qual` in the file's directory (with the blob the file has where it runs), runs
/// `@EXTRA@`, and prints the record.
const STUB: &str = r#"#!/bin/sh
printf '%s\n' "$*" >> '@LOG@'
[ "$1" = record ] && [ "$5" = --format ] && [ "$6" = json ] || { echo "unexpected: $*" >&2; exit 2; }
path=${3%%:*}
blob=$(git hash-object "$path") || exit 1
line="{\"id\":\"@ID@\",\"subject\":\"$path\",\"kind\":\"$2\",\"summary\":\"$4\",\"blob\":\"$blob\"}"
printf '%s\n' "$line" >> "$(dirname "$path")/.qual"
@EXTRA@
printf '%s\n' "$line"
"#;

struct Stub {
    _d: tempfile::TempDir,
    prog: String,
    log: PathBuf,
}

fn stub(extra: &str) -> Stub {
    let d = tempfile::tempdir().unwrap();
    let log = d.path().join("calls.log");
    let prog = d.path().join("qualifier");
    std::fs::write(
        &prog,
        STUB.replace("@LOG@", &log.to_string_lossy())
            .replace("@ID@", ID)
            .replace("@EXTRA@", extra),
    )
    .unwrap();
    std::fs::set_permissions(&prog, std::fs::Permissions::from_mode(0o755)).unwrap();
    Stub {
        prog: prog.to_string_lossy().into_owned(),
        log,
        _d: d,
    }
}

/// Each run of the stub, as its arguments.
fn calls(s: &Stub) -> Vec<String> {
    std::fs::read_to_string(&s.log)
        .map(|t| t.lines().map(str::to_string).collect())
        .unwrap_or_default()
}

/// The repository as the test left it before cake red: main where it was, the wip checked out,
/// clean, and no other worktree.
fn untouched(p: &Path, main: &str) {
    assert_eq!(git(p, &["rev-parse", "main"]), main);
    assert_eq!(git(p, &["symbolic-ref", "--short", "HEAD"]), "wip");
    assert_eq!(git(p, &["status", "--porcelain"]), "");
    assert_eq!(git(p, &["worktree", "list"]).lines().count(), 1);
}

#[test]
fn the_record_is_made_at_the_base_and_its_qual_committed_alone_onto_the_base_branch() {
    let d = lib_repo();
    let p = d.path();
    let q = stub("");
    let (main, wip) = (git(p, &["rev-parse", "main"]), git(p, &["rev-parse", "wip"]));
    let r = red::red(
        p,
        "main",
        "blocker",
        "src/lib.rs:5:7",
        "retry budget is bounded",
        None,
        &q.prog,
    )
    .unwrap();
    assert_eq!(
        calls(&q),
        ["record blocker src/lib.rs:5:7 retry budget is bounded --format json"]
    );
    assert_eq!(r.record, ID);
    assert_eq!((r.branch.as_str(), r.was.as_str()), ("main", main.as_str()));
    // main moved by one commit, which holds the .qual alone
    assert_eq!(git(p, &["rev-parse", "main"]), r.commit);
    assert_eq!(git(p, &["rev-parse", &format!("{}^", r.commit)]), main);
    assert_eq!(git(p, &["diff", "--name-only", &main, &r.commit]), "src/.qual");
    assert_eq!(r.files, ["src/.qual"]);
    assert!(r.selector.is_none());
    // recorded on the base's text, not the wip's
    let qual = git(p, &["show", &format!("{}:src/.qual", r.commit)]);
    assert!(
        qual.contains(&git(p, &["rev-parse", &format!("{main}:src/lib.rs")])),
        "{qual}"
    );
    assert!(!qual.contains(&git(p, &["rev-parse", "wip:src/lib.rs"])), "{qual}");
    // the wip, the checkout and the worktrees are as they were
    assert_eq!(git(p, &["rev-parse", "wip"]), wip);
    untouched(p, &r.commit);
}

#[test]
fn with_a_selector_the_record_and_an_empty_selector_for_the_item_are_one_commit() {
    let d = lib_repo();
    let p = d.path();
    let q = stub("");
    let main = git(p, &["rev-parse", "main"]);
    let r = red::red(
        p,
        "main",
        "blocker",
        "src/lib.rs:6",
        "retry budget is bounded",
        Some("retry-bounded"),
        &q.prog,
    )
    .unwrap();
    assert_eq!(r.files, ["src/.qual", "cake/selectors/retry-bounded.toml"]);
    assert_eq!(
        git(p, &["diff", "--name-only", &main, &r.commit]),
        "cake/selectors/retry-bounded.toml\nsrc/.qual"
    );
    let n = r.selector.clone().unwrap();
    assert_eq!(
        (n.item.as_str(), n.lines, n.file.as_str()),
        (
            "function_item retry_budget",
            (5, 7),
            "cake/selectors/retry-bounded.toml"
        )
    );
    // the selector names the record and finds the item at the location, in that file
    let text = git(
        p,
        &["show", &format!("{}:cake/selectors/retry-bounded.toml", r.commit)],
    );
    let s = Selector::parse("retry-bounded", &text).unwrap();
    assert_eq!(s.record, ID);
    assert_eq!(s.finds.len(), 1);
    assert_eq!(s.finds[0].lang, Lang::Rust);
    assert_eq!(
        s.finds[0].query,
        r#"(function_item name: (identifier) @name (#eq? @name "retry_budget")) @item"#
    );
    assert_eq!(s.finds[0].paths, ["src/lib.rs"]);
    assert_eq!(n.query, s.finds[0].query);
    untouched(p, &r.commit);
    // red: at the base it selects nothing
    let at_base = selector::resolve(p, &r.commit, &r.commit, &[], &s, None).unwrap();
    assert!(at_base.is_empty());
    // with the wip on the new base, it selects exactly the lines retry_budget changed
    git(p, &["rebase", "-q", "main"]);
    let us = units(p, "main", "wip").unwrap();
    let sel = selector::resolve(p, "main", "wip", &us, &s, None).unwrap();
    assert_eq!(sel.lines(), ["src/lib.rs:-6", "src/lib.rs:+6-7"]);
    // the name is taken now: nothing more is recorded
    let main = git(p, &["rev-parse", "main"]);
    let err = red::red(p, "main", "blocker", "src/lib.rs:6", "again", Some("retry-bounded"), &q.prog)
        .unwrap_err()
        .to_string();
    assert!(err.contains("already"), "{err}");
    assert_eq!(calls(&q).len(), 1);
    assert_eq!(git(p, &["rev-parse", "main"]), main);
}

#[test]
fn the_item_at_a_line_is_the_innermost_definition_holding_it() {
    let at = |lang: Lang, src: &str, from: usize, to: usize| {
        selector::item_at(lang, src, from, to)
            .unwrap()
            .map(|i| (i.kind, i.name, i.lines))
    };
    let item = |kind: &str, name: &str, lines: (usize, usize)| Some((kind.to_string(), name.to_string(), lines));
    // a method inside an impl: the method, not the impl
    assert_eq!(at(Lang::Rust, LIB_BASE, 11, 11), item("function_item", "new", (10, 12)));
    assert_eq!(
        at(Lang::Rust, LIB_BASE, 5, 7),
        item("function_item", "retry_budget", (5, 7))
    );
    // a line between items, or lines no one item holds, have none
    assert_eq!(at(Lang::Rust, LIB_BASE, 4, 4), None);
    assert_eq!(at(Lang::Rust, LIB_BASE, 3, 5), None);
    // Python's tags too
    let py = "class Budget:\n    def bound(self, n):\n        return min(n, 5)\n";
    assert_eq!(at(Lang::Python, py, 3, 3), item("function_definition", "bound", (2, 3)));
    assert_eq!(at(Lang::Python, py, 1, 1), item("class_definition", "Budget", (1, 3)));
    // a grammar crate that ships no tags query names no item
    assert_eq!(at(Lang::Toml, "[a]\nb = 1\n", 2, 2), None);
    // the query finds the item again
    let i = selector::item_at(Lang::Rust, LIB_BASE, 6, 6).unwrap().unwrap();
    assert_eq!(
        selector::find_spans(Lang::Rust, &i.query(), LIB_BASE).unwrap(),
        [(5, 7)]
    );
}

#[test]
fn nothing_is_recorded_when_the_selector_cannot_be_written() {
    let d = lib_repo();
    let p = d.path();
    let q = stub("");
    let main = git(p, &["rev-parse", "main"]);
    for (loc, name, why) in [
        ("src/lib.rs:4", "x", "no item holds src/lib.rs:4"),
        ("src/lib.rs", "x", "path:N"),
        ("Cargo.toml:2", "x", "no tags query"),
        ("src/gone.rs:1", "x", "src/gone.rs is not in main"),
        ("src/lib.rs:6", "../x", "a name is"),
    ] {
        let err = red::red(p, "main", "blocker", loc, "m", Some(name), &q.prog)
            .unwrap_err()
            .to_string();
        assert!(err.contains(why), "{loc} {name}: {err}");
    }
    assert!(calls(&q).is_empty(), "{:?}", calls(&q));
    untouched(p, &main);
}

#[test]
fn the_base_must_be_a_local_branch_no_checkout_has() {
    let d = lib_repo();
    let p = d.path();
    let q = stub("");
    let main = git(p, &["rev-parse", "main"]);
    let err = red::red(p, &main, "blocker", "src/lib.rs:6", "m", None, &q.prog)
        .unwrap_err()
        .to_string();
    assert!(err.contains("not a local branch"), "{err}");
    // main checked out: committing onto it elsewhere would leave that checkout behind
    git(p, &["checkout", "-q", "main"]);
    let err = red::red(p, "main", "blocker", "src/lib.rs:6", "m", None, &q.prog)
        .unwrap_err()
        .to_string();
    assert!(err.contains("has main checked out"), "{err}");
    assert!(calls(&q).is_empty(), "{:?}", calls(&q));
    assert_eq!(git(p, &["rev-parse", "main"]), main);
    assert_eq!(git(p, &["worktree", "list"]).lines().count(), 1);
}

#[test]
fn a_record_that_fails_or_writes_more_than_a_qual_file_commits_nothing() {
    let d = lib_repo();
    let p = d.path();
    let main = git(p, &["rev-parse", "main"]);
    for (extra, why) in [
        ("echo note > notes.txt", "notes.txt"),
        ("echo 'no such record' >&2; exit 3", "no such record"),
    ] {
        let q = stub(extra);
        let err = red::red(p, "main", "blocker", "src/lib.rs:6", "m", Some("x"), &q.prog)
            .unwrap_err()
            .to_string();
        assert!(err.contains(why), "{err}");
        assert_eq!(calls(&q).len(), 1);
        untouched(p, &main);
    }
}
