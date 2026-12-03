//! Pressure, step 3 of docs/selectors.md: every re-resolve compares each named selector's selection
//! with its record in the previous cake.lock. The signals are empty, grew, shrank, vanished,
//! overlap and crumbs, plus first for a selector the lock has no comparable record of. Lines are
//! compared by path, side and text, so a rebase that only moves them is no change. Overlap is the
//! one signal that refuses `ice`; it is resolve's contest, named by the selectors that hold it.

use std::path::Path;
use std::process::Command;

use cake_core::cut::Cut;
use cake_core::derive::{Facts, FileStat, Place};
use cake_core::lock::{Lock, ice, stale};
use cake_core::pressure::{self, Pressure, Signal};
use cake_core::qual;
use cake_core::selector::{self, Record, Selector};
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

/// A file: its path, its content in the base and in the wip (`None`: no such file there).
type File<'a> = (&'a str, Option<&'a str>, Option<&'a str>);

/// A repo whose `main` has each file's base content and whose `wip`, one commit on `main`, has its
/// wip content. Selector files are written to the checkout afterwards, outside the diff.
fn repo(files: &[File]) -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    git(p, &["init", "-q", "-b", "main"]);
    for (k, v) in [
        ("user.email", "me@x"),
        ("user.name", "me"),
        ("core.autocrlf", "false"),
    ] {
        git(p, &["config", k, v]);
    }
    for (side, msg) in [(0, "base"), (1, "wip")] {
        for (path, base, wip) in files {
            write(p, path, if side == 0 { *base } else { *wip });
        }
        git(p, &["add", "-A"]);
        git(p, &["commit", "-q", "--allow-empty", "-m", msg]);
        if side == 0 {
            git(p, &["checkout", "-q", "-b", "wip"]);
        }
    }
    d
}

fn write(p: &Path, path: &str, text: Option<&str>) {
    let at = p.join(path);
    match text {
        Some(t) => {
            std::fs::create_dir_all(at.parent().unwrap()).unwrap();
            std::fs::write(at, t).unwrap()
        }
        None => {
            let _ = std::fs::remove_file(at);
        }
    }
}

/// Write `files` and stage only them (the selector files stay out of the diff).
fn stage(p: &Path, files: &[(&str, Option<&str>)]) {
    let mut add = vec!["add", "-A", "--"];
    for (path, text) in files {
        write(p, path, *text);
        add.push(path);
    }
    git(p, &add);
}

/// One more commit on `branch` with `files` (an amend of the wip, or main moving on).
fn commit(p: &Path, branch: &str, files: &[(&str, Option<&str>)]) {
    git(p, &["checkout", "-q", branch]);
    stage(p, files);
    git(p, &["commit", "-q", "--allow-empty", "-m", "next"]);
}

/// The wip rebased onto main as it is now: `wip` is one commit on `main` with `files`.
fn rewip(p: &Path, files: &[(&str, Option<&str>)]) {
    git(p, &["checkout", "-q", "-B", "wip", "main"]);
    stage(p, files);
    git(p, &["commit", "-q", "-m", "wip"]);
}

/// Write `cake/selectors/<name>.toml` for each (name, text) into the checkout.
fn selectors(p: &Path, files: &[(&str, &str)]) {
    let dir = p.join(selector::DIR);
    std::fs::create_dir_all(&dir).unwrap();
    for (name, text) in files {
        std::fs::write(dir.join(format!("{name}.toml")), text).unwrap();
    }
}

const RECORD: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// A selector file with one tree-sitter find for the Rust function `item`.
fn sel(name: &str, side: &str, item: &str) -> String {
    format!(
        "name = {name:?}\nrecord = {RECORD:?}\nside = {side:?}\n\n[[find]]\nengine = \"tree-sitter\"\nlang = \"rust\"\nquery = '''{}'''\n",
        func(item)
    )
}

fn func(item: &str) -> String {
    format!(r#"(function_item name: (identifier) @name (#eq? @name "{item}")) @item"#)
}

const LIB_BASE: &str = "pub fn keep() -> u32 {
    1
}

pub fn retry_budget(n: u32) -> u32 {
    n * 2
}

pub fn other() -> u32 {
    3
}
";

/// Three hunks: `keep` (-2 +2), `retry_budget` (-6 +6 +7) and `other` (-10 +11).
const LIB_WIP: &str = "pub fn keep() -> u32 {
    10
}

pub fn retry_budget(n: u32) -> u32 {
    let cap = 5;
    n.min(cap)
}

pub fn other() -> u32 {
    30
}
";

fn lib_repo() -> tempfile::TempDir {
    repo(&[("src/lib.rs", Some(LIB_BASE), Some(LIB_WIP))])
}

/// A plan of slices `s1`, `s2`, ... (each standing on the one before), each `(selects, take)`,
/// and a fridge taking `fridge`.
fn plan(slices: &[(&[&str], &[&str])], fridge: &[&str]) -> String {
    let list = |t: &[&str]| {
        t.iter()
            .map(|s| format!("{s:?}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut out = String::new();
    for (i, (selects, take)) in slices.iter().enumerate() {
        out += &format!(
            "[[slice]]\nid = \"s{n}\"\ntitle = \"s{n}\"\nselects = [{}]\ntake = [{}]\n\n",
            list(selects),
            list(take),
            n = i + 1
        );
    }
    out + &format!("[fridge]\ntake = [{}]\n", list(fridge))
}

/// `ice` over main..wip: every signal but overlap leaves it iced.
fn iced(p: &Path, plan: &str) -> Lock {
    let cut = Cut::parse(plan).unwrap();
    ice(p, "main", "wip", plan, &cut).unwrap_or_else(|why| panic!("not iced: {why:?}\n{plan}"))
}

fn problems(p: &Path, plan: &str) -> Vec<String> {
    let cut = Cut::parse(plan).unwrap();
    match ice(p, "main", "wip", plan, &cut) {
        Ok(_) => vec![],
        Err(why) => why,
    }
}

/// The plan with its selections attached over main..wip.
fn attached(p: &Path, plan: &str) -> Cut {
    let cut = Cut::parse(plan).unwrap();
    selector::attached(&cut, p, "main", "wip", None, None)
        .unwrap()
        .into_owned()
}

/// The pressure of `plan` over main..wip against the lock `prev`.
fn pressure_of(p: &Path, plan: &str, prev: Option<&Lock>) -> Pressure {
    let us = units(p, "main", "wip").unwrap();
    pressure::of(&us, &attached(p, plan), prev)
}

/// Each row as (signal, slice, selector, lines), in order.
fn rows(x: &Pressure) -> Vec<(Signal, String, String, Vec<String>)> {
    x.rows
        .iter()
        .map(|r| (r.signal, r.slice.clone(), r.selector.clone(), r.lines.clone()))
        .collect()
}

fn row(signal: Signal, slice: &str, selector: &str, lines: &[&str]) -> (Signal, String, String, Vec<String>) {
    (
        signal,
        slice.into(),
        selector.into(),
        lines.iter().map(|l| l.to_string()).collect(),
    )
}

/// `retry_budget` with one more line in it.
fn grown() -> String {
    LIB_WIP.replace("    let cap = 5;\n", "    let cap = 5;\n    let floor = 1;\n")
}

#[test]
fn an_empty_selection_is_red_work_to_do_and_ice_still_ices() {
    let d = lib_repo();
    let p = d.path();
    selectors(
        p,
        &[
            ("later", &sel("later", "both", "not_written_yet")),
            ("retry", &sel("retry", "both", "retry_budget")),
        ],
    );
    let text = plan(&[(&["retry", "later"], &[]), (&[], &["src/**"])], &[]);
    // no lock yet: `later` finds nothing (red), `retry` is a first resolution
    let x = pressure_of(p, &text, None);
    assert_eq!(
        rows(&x),
        [
            row(Signal::Empty, "s1", "later", &[]),
            row(Signal::First, "s1", "retry", &["src/lib.rs:-6", "src/lib.rs:+6-7"]),
        ]
    );
    assert_eq!(
        x.rows[0].text(),
        "empty later in s1: no changed line inside its 0 spans yet (red: work to do)"
    );
    // red is information: ice ices
    let lock = iced(p, &text);
    // against that lock nothing moved: `later` is still red, `retry` says nothing
    let x = pressure_of(p, &text, Some(&lock));
    assert_eq!(rows(&x), [row(Signal::Empty, "s1", "later", &[])]);
}

#[test]
fn grew_shows_the_new_lines_and_the_spans_they_are_in() {
    let d = lib_repo();
    let p = d.path();
    selectors(p, &[("retry", &sel("retry", "both", "retry_budget"))]);
    let text = plan(&[(&["retry"], &[]), (&[], &["src/**"])], &[]);
    let lock = iced(p, &text);
    commit(p, "wip", &[("src/lib.rs", Some(&grown()))]);
    let x = pressure_of(p, &text, Some(&lock));
    assert_eq!(rows(&x), [row(Signal::Grew, "s1", "retry", &["src/lib.rs:+7"])]);
    assert_eq!(x.rows[0].spans, ["src/lib.rs:+5-9"]);
    assert_eq!(x.rows[0].count, 1);
    assert_eq!(
        x.rows[0].text(),
        "grew retry in s1: +1 changed line src/lib.rs:+7, in span src/lib.rs:+5-9"
    );
    // information, not a failure
    iced(p, &text);
}

#[test]
fn shrank_is_shown_without_a_witness_verdict() {
    let d = lib_repo();
    let p = d.path();
    selectors(p, &[("retry", &sel("retry", "both", "retry_budget"))]);
    let text = plan(&[(&["retry"], &[]), (&[], &["src/**"])], &[]);
    let lock = iced(p, &text);
    // `let cap = 5;` is gone; `n.min(cap)` only moved up a line, so it is no change
    commit(
        p,
        "wip",
        &[("src/lib.rs", Some(&LIB_WIP.replace("    let cap = 5;\n", "")))],
    );
    let x = pressure_of(p, &text, Some(&lock));
    assert_eq!(rows(&x), [row(Signal::Shrank, "s1", "retry", &["src/lib.rs:+6"])]);
    assert_eq!(
        x.rows[0].text(),
        "shrank retry in s1: -1 changed line src/lib.rs:+6 (as the lock numbered it); no witness verdict: witnesses are build step 4, not built yet"
    );
    assert!(x.rows[0].note.contains("no witness verdict"));
    iced(p, &text);
}

#[test]
fn vanished_is_shown_first() {
    let d = lib_repo();
    let p = d.path();
    selectors(
        p,
        &[
            ("a-keep", &sel("a-keep", "both", "keep")),
            ("z-retry", &sel("z-retry", "both", "retry_budget")),
        ],
    );
    let text = plan(&[(&["a-keep", "z-retry"], &[]), (&[], &["src/**"])], &[]);
    let lock = iced(p, &text);
    // retry_budget is the base's again (none of its lines change); keep grows a line
    let wip = LIB_BASE.replace("    1\n", "    let k = 1;\n    10\n");
    commit(p, "wip", &[("src/lib.rs", Some(&wip))]);
    let x = pressure_of(p, &text, Some(&lock));
    assert_eq!(
        rows(&x),
        [
            row(Signal::Vanished, "s1", "z-retry", &["src/lib.rs:-6", "src/lib.rs:+6-7"]),
            row(Signal::Grew, "s1", "a-keep", &["src/lib.rs:+2"]),
        ]
    );
    assert_eq!(
        x.rows[0].text(),
        "vanished z-retry in s1: selected 3 changed lines in the lock and none now: src/lib.rs:-6 src/lib.rs:+6-7 (as the lock numbered them)"
    );
    // in `cake show`'s section of the slice too
    let by = x.by_slice(&attached(p, &text));
    assert_eq!(by.len(), 1);
    assert_eq!(by[0].slice, "s1");
    assert_eq!(by[0].rows[0].signal, Signal::Vanished);
    // the claim is at risk, but that is for a person to read: ice ices
    iced(p, &text);
}

#[test]
fn overlap_is_resolves_contest_named_by_its_selectors_and_refuses_ice() {
    let d = lib_repo();
    let p = d.path();
    selectors(
        p,
        &[
            ("retry", &sel("retry", "both", "retry_budget")),
            ("retry-too", &sel("retry-too", "after", "retry_budget")),
        ],
    );
    // two selectors on the same lines, in two slices: contested, so ice refuses
    let text = plan(&[(&["retry"], &[]), (&["retry-too"], &["src/**"])], &[]);
    let why = problems(p, &text);
    assert!(
        why.iter()
            .any(|w| w.starts_with("contested: src/lib.rs:+6-7 in src/lib.rs#")),
        "{why:?}"
    );
    let x = pressure_of(p, &text, None);
    let overlap: Vec<_> = x
        .rows
        .iter()
        .filter(|r| r.signal == Signal::Overlap)
        .collect();
    assert_eq!(overlap.len(), 2, "{:?}", x.rows);
    assert_eq!(
        (overlap[0].slice.as_str(), overlap[0].selector.as_str()),
        ("s1", "retry")
    );
    assert_eq!(overlap[0].lines, ["src/lib.rs:+6-7"]);
    assert_eq!(overlap[0].with, ["retry-too in s2"]);
    assert_eq!(
        overlap[0].text(),
        "overlap retry in s1: src/lib.rs:+6-7 also claimed by retry-too in s2; ice refuses until one narrows"
    );
    assert_eq!(
        (overlap[1].slice.as_str(), overlap[1].selector.as_str()),
        ("s2", "retry-too")
    );
    assert_eq!(overlap[1].with, ["retry in s1"]);

    // a selector against another slice's line selector is the same contest; the other claim is take
    let text = plan(&[(&["retry"], &[]), (&[], &["src/lib.rs:+6", "src/**"])], &[]);
    assert!(!problems(p, &text).is_empty());
    let x = pressure_of(p, &text, None);
    let overlap: Vec<_> = x
        .rows
        .iter()
        .filter(|r| r.signal == Signal::Overlap)
        .collect();
    assert_eq!(overlap.len(), 1, "{:?}", x.rows);
    assert_eq!(overlap[0].lines, ["src/lib.rs:+6"]);
    assert_eq!(overlap[0].with, ["take in s2"]);

    // two selectors of one slice on the same lines: no contest, so no overlap, and iced
    let text = plan(&[(&["retry", "retry-too"], &[]), (&[], &["src/**"])], &[]);
    iced(p, &text);
    assert!(
        pressure_of(p, &text, None)
            .rows
            .iter()
            .all(|r| r.signal != Signal::Overlap)
    );
}

#[test]
fn crumbs_are_changed_lines_no_selector_claims() {
    let d = repo(&[
        ("src/lib.rs", Some(LIB_BASE), Some(LIB_WIP)),
        ("docs/a.md", Some("a\n"), Some("b\n")),
        ("README.txt", Some("a\n"), Some("b\n")),
    ]);
    let p = d.path();
    selectors(p, &[("retry", &sel("retry", "both", "retry_budget"))]);
    // s1 selects retry_budget and takes the rest of src/lib.rs by path; s2 only takes
    let text = plan(&[(&["retry"], &["src/lib.rs"]), (&[], &["docs/**"])], &["README.txt"]);
    let lock = iced(p, &text);
    let x = pressure_of(p, &text, Some(&lock));
    // s1's lines held by take alone are its crumbs; s2 selects nothing, so it has no pressure;
    // the fridge's line has its reason
    assert_eq!(
        rows(&x),
        [row(
            Signal::Crumbs,
            "s1",
            "",
            &["src/lib.rs:-2", "src/lib.rs:+2", "src/lib.rs:-10", "src/lib.rs:+11"]
        )]
    );
    assert_eq!(
        x.rows[0].text(),
        "crumbs in s1: 4 changed lines held by take, by no selector: src/lib.rs:-2 src/lib.rs:+2 src/lib.rs:-10 src/lib.rs:+11"
    );

    // a line no owner claims is `cake crumbs`' unassigned line: ice refuses it as before (the
    // invariant), and the table names it
    let text = plan(&[(&["retry"], &["src/lib.rs"]), (&[], &["docs/**"])], &[]);
    let why = problems(p, &text);
    assert!(
        why.iter().any(|w| w.starts_with("unassigned: README.txt#")),
        "{why:?}"
    );
    let x = pressure_of(p, &text, Some(&lock));
    let none: Vec<_> = x.rows.iter().filter(|r| r.slice.is_empty()).collect();
    assert_eq!(none.len(), 1, "{:?}", x.rows);
    assert_eq!(none[0].signal, Signal::Crumbs);
    assert!(none[0].lines[0].starts_with("README.txt#"), "{:?}", none[0]);
    assert!(
        none[0].text().starts_with("crumbs no owner: 2 changed lines no owner claims: README.txt#"),
        "{}",
        none[0].text()
    );

    // a plan that selects nothing has no pressure at all
    let take_only = plan(&[(&[], &["src/**", "docs/**"])], &["README.txt"]);
    assert!(pressure_of(p, &take_only, None).is_empty());
}

#[test]
fn a_rebase_that_only_moves_lines_is_neither_grew_nor_shrank() {
    let d = lib_repo();
    let p = d.path();
    selectors(p, &[("retry", &sel("retry", "both", "retry_budget"))]);
    let text = plan(&[(&["retry"], &[]), (&[], &["src/**"])], &[]);
    let lock = iced(p, &text);
    // main moves on with three lines above everything, and the wip is rebased onto it
    let head = "// moved\n// down\n\n";
    commit(p, "main", &[("src/lib.rs", Some(&format!("{head}{LIB_BASE}")))]);
    rewip(p, &[("src/lib.rs", Some(&format!("{head}{LIB_WIP}")))]);
    let now = iced(p, &text);
    // every number moved ...
    assert_eq!(now.selectors[0].spans, ["src/lib.rs:-8-10", "src/lib.rs:+8-11"]);
    assert_ne!(now.selectors[0].spans, lock.selectors[0].spans);
    // ... and nothing grew or shrank
    let x = pressure_of(p, &text, Some(&lock));
    assert!(x.rows.is_empty(), "{:?}", x.rows);
    // an edited line is one line gone and one new
    let edited = format!("{head}{}", LIB_WIP.replace("let cap = 5;", "let cap = 6;"));
    commit(p, "wip", &[("src/lib.rs", Some(&edited))]);
    let x = pressure_of(p, &text, Some(&now));
    assert_eq!(
        rows(&x),
        [
            row(Signal::Grew, "s1", "retry", &["src/lib.rs:+9"]),
            row(Signal::Shrank, "s1", "retry", &["src/lib.rs:+9"]),
        ]
    );
}

#[test]
fn a_lock_written_before_the_field_still_reads_and_never_says_grew_or_shrank() {
    let d = lib_repo();
    let p = d.path();
    selectors(
        p,
        &[
            ("later", &sel("later", "both", "not_written_yet")),
            ("retry", &sel("retry", "both", "retry_budget")),
        ],
    );
    let text = plan(&[(&["retry", "later"], &[]), (&[], &["src/**"])], &[]);
    let lock = iced(p, &text);
    let r = lock.selectors.iter().find(|r| r.name == "retry").unwrap();
    assert_eq!(r.selected.as_ref().map(Vec::len), Some(3));
    assert!(lock.to_toml().contains("selected = ["), "{}", lock.to_toml());
    assert_eq!(Lock::parse(&lock.to_toml()).unwrap(), lock);

    // the lock as main wrote it before this field: no `selected` key
    let old = Lock {
        selectors: lock
            .selectors
            .iter()
            .map(|r| Record {
                selected: None,
                ..r.clone()
            })
            .collect(),
        ..lock.clone()
    };
    let old_text = old.to_toml();
    assert!(!old_text.contains("selected ="), "{old_text}");
    assert_eq!(Lock::parse(&old_text).unwrap(), old);
    // a literal one, key by key as main writes a record
    let literal = "plan_sha256 = \"p\"\nbase = \"b\"\nwip = \"w\"\nfinal_tree = \"t\"\n\n[[steps]]\nowner = \"s1\"\ntree = \"t\"\n\n[[selectors]]\nname = \"retry\"\nfile_sha256 = \"f\"\nengine = \"tree-sitter\"\nversions = [\"tree-sitter 0.27.2\"]\ninputs_sha256 = \"i\"\nspans = [\"src/lib.rs:+5-8\"]\nlines = 3\nselected_sha256 = \"s\"\n";
    let l = Lock::parse(literal).unwrap();
    assert_eq!(l.selectors[0].selected, None);
    assert_eq!(l.selectors[0].lines, 3);

    // `ice --check`: an old lock whose resolutions did not change is not stale for lacking the field
    let now = iced(p, &text);
    assert!(stale(&old, &now).is_empty(), "{:?}", stale(&old, &now));

    // no previous resolution: only empty or a first resolution, never grew or shrank
    commit(p, "wip", &[("src/lib.rs", Some(&grown()))]);
    let x = pressure_of(p, &text, Some(&old));
    assert_eq!(
        rows(&x),
        [
            row(Signal::Empty, "s1", "later", &[]),
            row(Signal::First, "s1", "retry", &["src/lib.rs:-6", "src/lib.rs:+6-8"]),
        ]
    );
    // nor vanished: retry_budget back to the base's reads as empty against the old lock
    commit(p, "wip", &[("src/lib.rs", Some(&LIB_BASE.replace("    3\n", "    33\n")))]);
    let x = pressure_of(p, &text, Some(&old));
    assert_eq!(
        x.rows.iter().map(|r| r.signal).collect::<Vec<_>>(),
        [Signal::Empty, Signal::Empty]
    );
    // the same wip against the new lock: retry vanished
    let x = pressure_of(p, &text, Some(&lock));
    assert_eq!(x.rows[0].signal, Signal::Vanished);
    assert_eq!(x.rows[0].selector, "retry");
}

#[test]
fn cake_show_has_a_pressure_section_per_slice_in_text_and_json() {
    let d = repo(&[
        ("src/lib.rs", Some(LIB_BASE), Some(LIB_WIP)),
        ("docs/a.md", Some("a\n"), Some("b\n")),
    ]);
    let p = d.path();
    selectors(
        p,
        &[
            ("a-keep", &sel("a-keep", "both", "keep")),
            ("z-retry", &sel("z-retry", "both", "retry_budget")),
            ("later", &sel("later", "both", "not_written_yet")),
        ],
    );
    let text = plan(
        &[
            (&["a-keep", "z-retry"], &[]),
            (&["later"], &["src/**", "docs/**"]),
        ],
        &[],
    );
    let lock = iced(p, &text);
    let wip = LIB_BASE.replace("    1\n", "    let k = 1;\n    10\n");
    commit(p, "wip", &[("src/lib.rs", Some(&wip))]);
    let x = pressure_of(p, &text, Some(&lock));
    let cut = attached(p, &text);
    // the table (ice): vanished first, then by signal
    assert_eq!(
        x.table(),
        "pressure\n  vanished z-retry in s1: selected 3 changed lines in the lock and none now: src/lib.rs:-6 src/lib.rs:+6-7 (as the lock numbered them)\n  empty later in s2: no changed line inside its 0 spans yet (red: work to do)\n  grew a-keep in s1: +1 changed line src/lib.rs:+2, in span src/lib.rs:+1-4\n  crumbs in s2: 2 changed lines held by take, by no selector: docs/a.md:-1 docs/a.md:+1\n"
    );
    // `cake show`: a section per slice, in plan order, vanished first in each
    assert_eq!(
        x.sections(&cut),
        "pressure\n  s1\n    vanished z-retry: selected 3 changed lines in the lock and none now: src/lib.rs:-6 src/lib.rs:+6-7 (as the lock numbered them)\n    grew a-keep: +1 changed line src/lib.rs:+2, in span src/lib.rs:+1-4\n  s2\n    empty later: no changed line inside its 0 spans yet (red: work to do)\n    crumbs: 2 changed lines held by take, by no selector: docs/a.md:-1 docs/a.md:+1\n"
    );
    let v = serde_json::to_value(x.by_slice(&cut)).unwrap();
    assert_eq!(v.as_array().unwrap().len(), 2);
    assert_eq!(v[0]["slice"], "s1");
    assert_eq!(v[0]["rows"][0]["signal"], "vanished");
    assert_eq!(v[0]["rows"][0]["selector"], "z-retry");
    assert_eq!(v[0]["rows"][0]["count"], 3);
    assert_eq!(
        v[0]["rows"][0]["lines"],
        serde_json::json!(["src/lib.rs:-6", "src/lib.rs:+6-7"])
    );
    assert_eq!(v[0]["rows"][1]["signal"], "grew");
    assert_eq!(
        v[0]["rows"][1]["spans"],
        serde_json::json!(["src/lib.rs:+1-4"])
    );
    assert_eq!(v[1]["slice"], "s2");
    assert_eq!(v[1]["rows"][0]["signal"], "empty");
    assert_eq!(v[1]["rows"][1]["signal"], "crumbs");
    assert_eq!(v[1]["rows"][1]["selector"], "");
    // and nothing here refuses ice
    iced(p, &text);
    // with nothing to say, the table says so
    assert_eq!(Pressure::default().table(), "pressure: none\n");
}

/// The PR body of slice `s1` whose named selectors are `names`, resolved as `now` records them,
/// with `pressure` as its rows.
fn body(
    p: &Path,
    take: &[String],
    names: &[&str],
    now: &Lock,
    pressure: Vec<pressure::Row>,
) -> qual::Fields {
    let intent = r#"{"metabox":"1","type":"annotation","subject":"src/lib.rs","issuer":"seat:x","created_at":"2026-12-02T00:00:00Z","id":"int1","body":{"kind":"intent","summary":"Bound retries"}}"#;
    let records = qual::parse(intent);
    let f = Facts {
        slice: "s1".into(),
        commits: vec![],
        files: vec![FileStat {
            path: "src/lib.rs".into(),
            added: Some(2),
            deleted: Some(1),
        }],
        tests: vec![],
    };
    let place = Place {
        n: 1,
        m: 2,
        into: "main".into(),
        above: None,
    };
    let selectors = names
        .iter()
        .map(|n| {
            (
                Selector::load(&p.join(selector::DIR), n).unwrap(),
                now.selectors.iter().find(|r| r.name == *n).unwrap().clone(),
            )
        })
        .collect();
    let sel = qual::Selected {
        selectors,
        pressure,
    };
    qual::render("s1", take, &sel, &f, &place, &records).unwrap()
}

#[test]
fn the_pr_body_lists_each_selector_and_what_changed_since_the_last_serve() {
    let d = lib_repo();
    let p = d.path();
    selectors(
        p,
        &[
            ("retry", &sel("retry", "both", "retry_budget")),
            ("later", &sel("later", "both", "not_written_yet")),
        ],
    );
    let text = plan(&[(&["retry", "later"], &[]), (&[], &["src/**"])], &[]);
    let last = iced(p, &text);
    commit(p, "wip", &[("src/lib.rs", Some(&grown()))]);
    let now = iced(p, &text);
    let changes: Vec<pressure::Row> = now
        .selectors
        .iter()
        .flat_map(|r| {
            pressure::changes("s1", r, last.selectors.iter().find(|x| x.name == r.name))
        })
        .collect();
    assert_eq!(
        changes.iter().map(|r| r.signal).collect::<Vec<_>>(),
        [Signal::Empty, Signal::Grew]
    );
    let out = body(p, &[], &["retry", "later"], &now, changes.clone());
    // what it contains: each selector's name, record, query and the spans it resolved to
    for want in [
        "## Selectors\n\n### `retry`\n\nRecord `0123456789ab` · side both · 4 changed lines in 2 spans: `src/lib.rs:-5-7` `src/lib.rs:+5-9`\n",
        "tree-sitter, rust:\n\n```\n(function_item name: (identifier) @name (#eq? @name \"retry_budget\")) @item\n```\n",
        "### `later`\n\nRecord `0123456789ab` · side both · empty (red: no changed line inside its 0 spans yet)\n",
        // what changed since the last serve: grew, shrank, vanished, overlap (not empty: that is above)
        "## Since the last serve\n\n- **grew** `retry`: +1 changed line `src/lib.rs:+7`, in span `src/lib.rs:+5-9`\n",
    ] {
        assert!(out.body.contains(want), "{want:?} not in:\n{}", out.body);
    }
    assert!(!out.body.contains("**empty**"), "{}", out.body);
    // the inputs hash covers the pressure: the same slice with nothing changed is another hash
    let calm = body(p, &[], &["retry", "later"], &now, vec![]);
    assert_ne!(calm.inputs, out.inputs);
    assert!(
        calm.body
            .contains("## Since the last serve\n\nNothing grew, shrank, vanished or overlapped since the last iced lock.\n"),
        "{}",
        calm.body
    );
    // ... and the resolution: an edited selector file is another hash
    selectors(p, &[("retry", &sel("retry", "after", "retry_budget"))]);
    let edited = iced(p, &text);
    assert_ne!(
        body(p, &[], &["retry", "later"], &edited, changes).inputs,
        out.inputs
    );

    // a slice that only takes renders as it did: the same hash over the same inputs
    let plain = body(p, &["src/**".into()], &[], &now, vec![]);
    let records = qual::parse(r#"{"metabox":"1","type":"annotation","subject":"src/lib.rs","issuer":"seat:x","created_at":"2026-12-02T00:00:00Z","id":"int1","body":{"kind":"intent","summary":"Bound retries"}}"#);
    let before = cake_core::pins::sha256(
        &serde_json::json!({
            "renderer": qual::RENDERER,
            "slice": "s1",
            "take": ["src/**"],
            "place": [1, 2],
            "into": "main",
            "above": null,
            "files": [{"path": "src/lib.rs", "added": 2, "deleted": 1}],
            "tests": [],
            "intents": [&records[0]],
            "claims": [],
        })
        .to_string(),
    );
    assert_eq!(plain.inputs, before);
    assert!(plain.body.contains("## Selectors\n\n- `src/**`\n"), "{}", plain.body);
    assert!(!plain.body.contains("Since the last serve"), "{}", plain.body);
}
