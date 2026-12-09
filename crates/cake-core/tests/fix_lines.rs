//! `cake fix` on a plan that owns changed lines. A candidate is a whole hunk (`path#id`) and a
//! `cake move` only changes `take`, so a candidate whose hunk is split between owners, or whose
//! lines its owner holds through `selects`, is skipped with why instead of tried. A slice that
//! holds some lines through `selects` and others through `take` still gets its `take` hunks moved.

use std::path::Path;
use std::process::Command;

use cake_core::check::DEFAULT_TIMEOUT;
use cake_core::cut::Cut;
use cake_core::fix::fix;
use cake_core::selector;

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

/// main: README; wip: one commit writing every `(path, content)` given. Each selector file
/// `(name, text)` is written to the checkout afterwards, so it is not part of the diff.
fn repo(files: &[(&str, &str)], selectors: &[(&str, &str)]) -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    git(p, &["init", "-q", "-b", "main"]);
    git(p, &["config", "user.email", "me@x"]);
    git(p, &["config", "user.name", "me"]);
    std::fs::write(p.join("README"), "r\n").unwrap();
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "base"]);
    git(p, &["checkout", "-qb", "wip"]);
    for (f, t) in files {
        let path = p.join(f);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, t).unwrap();
    }
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "wip"]);
    for (name, text) in selectors {
        let dir = p.join(selector::DIR);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{name}.toml")), text).unwrap();
    }
    d
}

const RECORD: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// A selector file that selects every Rust function in the files `paths` matches.
fn functions(name: &str, paths: &str) -> String {
    format!(
        "name = {name:?}\nrecord = {RECORD:?}\n\n[[find]]\nengine = \"tree-sitter\"\nlang = \"rust\"\nquery = '''(function_item) @item'''\npaths = {paths:?}\n"
    )
}

/// Fails only a tree that has `crates/x/tests/reader.rs` without both files of `crates/x/data`.
const CHECK: &str =
    "sh -c 'if [ -f crates/x/tests/reader.rs ]; then test $(ls crates/x/data 2>/dev/null | wc -l) -eq 2; fi'";

/// A plan running [`CHECK`], with slices `(id, selects, take)` in order and an empty fridge.
fn plan(slices: &[(&str, &[&str], &[&str])]) -> String {
    let list = |t: &[&str]| {
        t.iter()
            .map(|s| format!("{s:?}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut out = format!("[meta]\ncheck = {CHECK:?}\n");
    for (id, selects, take) in slices {
        out += &format!(
            "\n[[slice]]\nid = {id:?}\ntitle = {id:?}\nselects = [{}]\ntake = [{}]\n",
            list(selects),
            list(take)
        );
    }
    out + "\n[fridge]\ntake = []\n"
}

/// The lead is real (`early`'s test names `data`, which `late` completes), but the test file is
/// one hunk whose two lines two slices hold. Moving `path#id` would take `mid`'s line too, so
/// `fix` skips the candidate, says who holds which lines, and moves nothing.
#[test]
fn a_hunk_split_between_owners_is_skipped_with_who_holds_which_lines() {
    let d = repo(
        &[
            ("crates/x/tests/reader.rs", "let dir = \"data\";\n// more\n"),
            ("crates/x/data/a.txt", "a\n"),
            ("crates/x/data/b.txt", "b\n"),
        ],
        &[],
    );
    let plan = plan(&[
        ("early", &[], &["crates/x/tests/reader.rs:+1", "crates/x/data/a.txt"]),
        ("mid", &[], &["crates/x/tests/reader.rs:+2"]),
        ("late", &[], &["crates/x/data/b.txt"]),
    ]);
    Cut::parse(&plan).expect("plan parses");
    let report = fix(d.path(), "main", "wip", &plan, None, None, 10, &[], DEFAULT_TIMEOUT)
        .expect("fix runs");
    assert!(!report.fixed);
    assert_eq!(report.stuck.as_deref(), Some("early"), "log: {}", report.log);
    assert!(report.moves.is_empty(), "moves: {:?}", report.moves);
    assert_eq!(report.plan, plan);
    assert_eq!(report.tried.len(), 1, "tried: {:?}", report.tried);
    let (m, why) = &report.tried[0];
    assert!(m.selector.starts_with("crates/x/tests/reader.rs#"), "{m:?}");
    assert_eq!(m.to, "late");
    assert!(why.starts_with("skipped: "), "{why}");
    assert!(
        why.contains(
            "is split between owners (early holds crates/x/tests/reader.rs:+1, mid holds crates/x/tests/reader.rs:+2)"
        ),
        "{why}"
    );
}

/// `early` holds its test file through a named selector, not `take`. A `cake move` of the hunk
/// would add `path#id` to `late`'s `take` while the selector still selects its lines for `early`
/// (a contest), and `fix` never edits a selector file: it skips the candidate and says why.
#[test]
fn a_hunk_held_through_selects_is_skipped_never_moved() {
    let reader = functions("reader", "crates/x/tests/**");
    let d = repo(
        &[
            ("crates/x/tests/reader.rs", "fn reader() {\n    let dir = \"data\";\n}\n"),
            ("crates/x/data/a.txt", "a\n"),
            ("crates/x/data/b.txt", "b\n"),
        ],
        &[("reader", reader.as_str())],
    );
    let plan = plan(&[
        ("early", &["reader"], &["crates/x/data/a.txt"]),
        ("late", &[], &["crates/x/data/b.txt"]),
    ]);
    Cut::parse(&plan).expect("plan parses");
    let report = fix(d.path(), "main", "wip", &plan, None, None, 10, &[], DEFAULT_TIMEOUT)
        .expect("fix runs");
    assert!(!report.fixed);
    assert_eq!(report.stuck.as_deref(), Some("early"), "log: {}", report.log);
    assert!(report.moves.is_empty(), "moves: {:?}", report.moves);
    assert_eq!(report.tried.len(), 1, "tried: {:?}", report.tried);
    let (m, why) = &report.tried[0];
    assert_eq!(m.to, "late");
    assert!(why.starts_with("skipped: early holds crates/x/tests/reader.rs#"), "{why}");
    assert!(
        why.contains("through selects = [\"reader\"]; a cake move changes take, never a selector file"),
        "{why}"
    );
}

/// `early` holds `src/lib.rs` through a named selector and its test file through `take`. The
/// selector does not touch the test file, so the `take` hunk moves forward as it would in a plan
/// with no selectors, and `early` keeps its `selects`.
#[test]
fn a_take_hunk_still_moves_when_its_slice_also_selects() {
    let helper = functions("helper", "crates/x/src/**");
    let d = repo(
        &[
            ("crates/x/src/lib.rs", "pub fn helper() -> u32 {\n    1\n}\n"),
            ("crates/x/tests/reader.rs", "let dir = \"data\";\n"),
            ("crates/x/data/a.txt", "a\n"),
            ("crates/x/data/b.txt", "b\n"),
        ],
        &[("helper", helper.as_str())],
    );
    let plan = plan(&[
        ("early", &["helper"], &["crates/x/tests/reader.rs", "crates/x/data/a.txt"]),
        ("late", &[], &["crates/x/data/b.txt"]),
    ]);
    Cut::parse(&plan).expect("plan parses");
    let report = fix(d.path(), "main", "wip", &plan, None, None, 10, &[], DEFAULT_TIMEOUT)
        .expect("fix runs");
    assert!(
        report.fixed,
        "stuck on {:?}, log: {}, tried: {:?}",
        report.stuck, report.log, report.tried
    );
    assert_eq!(report.moves.len(), 1, "moves: {:?}", report.moves);
    assert!(report.moves[0].selector.starts_with("crates/x/tests/reader.rs#"));
    assert_eq!(report.moves[0].to, "late");
    let after = Cut::parse(&report.plan).expect("fixed plan parses");
    let early = after.slices.iter().find(|s| s.id == "early").unwrap();
    assert_eq!(early.selects, vec!["helper".to_string()]);
}
