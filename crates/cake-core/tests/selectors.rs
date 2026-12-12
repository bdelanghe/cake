//! Named selectors, step 2 of docs/selectors.md: `cake/selectors/<name>.toml` files, `selects` on
//! a slice beside `take`, the tree-sitter engine (through ast-grep-core), `cake select`'s text and
//! the lock's resolution record. A selection is the base..wip changed lines inside the spans its
//! finds resolve to: on the wip for added lines, on the base for removed lines.

use std::path::Path;
use std::process::Command;

use cake_core::cut::Cut;
use cake_core::diff::lines;
use cake_core::lock::{Lock, ice, stale};
use cake_core::resolve::{claims, resolve};
use cake_core::selector::{self, Lang, Selector, Side};
use cake_core::tree::units;
use sha2::{Digest, Sha256};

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
/// wip content. Selector files are written to the checkout afterwards ([`selectors`]), so they
/// are not part of the diff.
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
            let at = p.join(path);
            match if side == 0 { base } else { wip } {
                Some(t) => {
                    std::fs::create_dir_all(at.parent().unwrap()).unwrap();
                    std::fs::write(at, t).unwrap()
                }
                None => {
                    let _ = std::fs::remove_file(at);
                }
            }
        }
        git(p, &["add", "-A"]);
        git(p, &["commit", "-q", "--allow-empty", "-m", msg]);
        if side == 0 {
            git(p, &["checkout", "-q", "-b", "wip"]);
        }
    }
    d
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

/// A selector file with one tree-sitter find.
fn sel(name: &str, side: &str, lang: &str, query: &str) -> String {
    format!(
        "name = {name:?}\nrecord = {RECORD:?}\nside = {side:?}\n\n[[find]]\nengine = \"tree-sitter\"\nlang = {lang:?}\nquery = '''{query}'''\n"
    )
}

const RETRY: &str = r#"(function_item name: (identifier) @name (#eq? @name "retry_budget")) @item"#;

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

/// The selection of selector `name` (from the checkout's `cake/selectors`) over main..wip.
fn select(p: &Path, name: &str) -> selector::Selection {
    let s = Selector::load(&p.join(selector::DIR), name).unwrap();
    let us = units(p, "main", "wip").unwrap();
    selector::resolve(p, "main", "wip", &us, &s, None).unwrap()
}

fn blob(p: &Path, tree: &str, path: &str) -> String {
    git(p, &["cat-file", "blob", &format!("{tree}:{path}")])
}

#[test]
fn a_selector_file_parses_and_a_bad_one_says_why() {
    let good = format!(
        "name = \"retry-budget\"\nrecord = \"{RECORD}\"\nside = \"after\"\n\n[[find]]\nengine = \"tree-sitter\"\nlang = \"rust\"\nquery = '''{RETRY}'''\n\n[[find]]\nengine = \"tree-sitter\"\nlang = \"rust\"\nquery = '''{RETRY}'''\npaths = \"crates/**/tests/**\"\n\n[witness]\nrun = \"cargo test retry_budget\"\n"
    );
    let s = Selector::parse("retry-budget", &good).unwrap();
    assert_eq!(s.name, "retry-budget");
    assert_eq!(s.record, RECORD);
    assert_eq!(s.side, Side::After);
    assert_eq!(s.finds.len(), 2);
    assert_eq!(s.finds[0].lang, Lang::Rust);
    assert_eq!(s.finds[0].engine, "tree-sitter");
    assert!(s.finds[0].paths.is_empty());
    assert_eq!(s.finds[1].paths, ["crates/**/tests/**"]);
    assert_eq!(s.witness.as_deref(), Some("cargo test retry_budget"));
    assert_eq!(
        s.file_sha256,
        format!("{:x}", Sha256::digest(good.as_bytes()))
    );
    // `side` is optional: both
    let both = sel("x", "both", "rust", RETRY).replace("side = \"both\"\n", "");
    assert_eq!(Selector::parse("x", &both).unwrap().side, Side::Both);
    // `paths` may be a list
    let many = format!(
        "{}paths = [\"a/**\", \"b/*.rs\"]\n",
        sel("x", "both", "rust", RETRY)
    );
    assert_eq!(
        Selector::parse("x", &many).unwrap().finds[0].paths,
        ["a/**", "b/*.rs"]
    );

    let bad = |name: &str, text: &str, says: &str| {
        let e = format!("{:#}", Selector::parse(name, text).unwrap_err());
        assert!(e.contains(says), "{says:?} not in the error: {e}\n{text}");
    };
    bad("other", &sel("x", "both", "rust", RETRY), "name");
    bad(
        "x",
        &sel("x", "both", "rust", RETRY).replace(RECORD, "abc"),
        "64",
    );
    bad(
        "x",
        &sel("x", "both", "rust", RETRY).replace(RECORD, &RECORD.to_uppercase()),
        "64",
    );
    bad(
        "x",
        &format!("name = \"x\"\nrecord = \"{RECORD}\"\n"),
        "[[find]]",
    );
    bad("x", &sel("x", "sideways", "rust", RETRY), "sideways");
    bad("x", &sel("x", "both", "cobol", RETRY), "cobol");
    bad(
        "x",
        &sel("x", "both", "rust", RETRY).replace("tree-sitter", "text"),
        "not built",
    );
    bad(
        "x",
        &sel("x", "both", "rust", RETRY).replace("tree-sitter", "grep"),
        "grep",
    );
    bad("x", &sel("x", "both", "rust", "(function_item"), "query");
    bad(
        "x",
        &sel("x", "both", "rust", "(no_such_node) @item"),
        "no_such_node",
    );
    bad(
        "x",
        &sel("x", "both", "rust", "(function_item) @f"),
        "@item",
    );
    bad(
        "x",
        &sel("x", "both", "rust", RETRY).replace("query =", "qeury ="),
        "qeury",
    );
    bad(
        "x",
        &format!("{}[witness]\nrun = 5\n", sel("x", "both", "rust", RETRY)),
        "run",
    );
}

#[test]
fn a_missing_selector_file_is_named() {
    let d = lib_repo();
    let p = d.path();
    let e = format!(
        "{:#}",
        Selector::load(&p.join(selector::DIR), "nope").unwrap_err()
    );
    assert!(e.contains("nope.toml"), "{e}");
    let why = problems(p, &plan(&[(&["nope"], &["src/**"])], &[]));
    assert!(why.iter().any(|w| w.contains("nope.toml")), "{why:?}");
}

#[test]
fn a_rust_item_query_selects_exactly_its_changed_lines_on_each_side() {
    let d = lib_repo();
    let p = d.path();
    selectors(
        p,
        &[
            ("both", &sel("both", "both", "rust", RETRY)),
            ("after", &sel("after", "after", "rust", RETRY)),
            ("before", &sel("before", "before", "rust", RETRY)),
        ],
    );
    let s = select(p, "both");
    assert_eq!(s.resolution.spans, ["src/lib.rs:-5-7", "src/lib.rs:+5-8"]);
    assert_eq!(s.lines(), ["src/lib.rs:-6", "src/lib.rs:+6-7"]);
    let atoms: Vec<String> = s.atoms.iter().map(|a| a.to_string()).collect();
    assert_eq!(atoms, ["src/lib.rs:-6", "src/lib.rs:+6", "src/lib.rs:+7"]);
    assert_eq!(s.atoms[1].text, "    let cap = 5;");
    assert_eq!(s.resolution.lines, 3);
    assert!(!s.cached);

    let s = select(p, "after");
    assert_eq!(s.resolution.spans, ["src/lib.rs:+5-8"]);
    assert_eq!(s.lines(), ["src/lib.rs:+6-7"]);
    let s = select(p, "before");
    assert_eq!(s.resolution.spans, ["src/lib.rs:-5-7"]);
    assert_eq!(s.lines(), ["src/lib.rs:-6"]);

    // `paths` narrows a find: a glob that misses the file finds nothing
    selectors(
        p,
        &[(
            "elsewhere",
            &format!(
                "{}paths = \"tests/**\"\n",
                sel("elsewhere", "both", "rust", RETRY)
            ),
        )],
    );
    assert!(select(p, "elsewhere").resolution.spans.is_empty());
}

#[test]
fn a_new_file_falls_entirely_inside_the_item_that_selects_it() {
    let retry = "use std::cmp::min;\n\n/// The most retries.\npub fn retry_budget(n: u32) -> u32 {\n    min(n, 5)\n}\n";
    let d = repo(&[
        (
            "src/lib.rs",
            Some("pub fn keep() {}\n"),
            Some("pub fn keep() {}\n\npub mod retry;\n"),
        ),
        ("src/retry.rs", None, Some(retry)),
        ("src/other.rs", None, Some("pub fn other() {}\n")),
    ]);
    let p = d.path();
    selectors(p, &[("retry", &sel("retry", "both", "rust", RETRY))]);
    let s = select(p, "retry");
    // the item is lines 4-6; the file it is in is new, so all of it is the item's
    assert_eq!(s.resolution.spans, ["src/retry.rs:+1-6"]);
    assert_eq!(s.lines(), ["src/retry.rs:+1-6"]);
    // and a slice that selects it holds the whole file; the rest goes by `take`
    let lock = iced(p, &plan(&[(&["retry"], &[]), (&[], &["src/**"])], &[]));
    assert_eq!(
        blob(p, &lock.steps[0].tree, "src/retry.rs"),
        retry.trim_end()
    );
    assert!(
        git(p, &["ls-tree", "-r", "--name-only", &lock.steps[0].tree])
            .lines()
            .all(|f| f != "src/other.rs"),
        "src/other.rs is not the selector's"
    );
}

#[test]
fn an_empty_selection_is_red_not_an_error() {
    // nothing it finds exists yet
    let d = repo(&[(
        "src/lib.rs",
        Some("pub fn keep() {}\n"),
        Some("pub fn keep() -> u8 { 1 }\n"),
    )]);
    let p = d.path();
    selectors(p, &[("retry", &sel("retry", "both", "rust", RETRY))]);
    let s = select(p, "retry");
    assert!(s.is_empty() && s.resolution.spans.is_empty() && s.resolution.lines == 0);
    let text = selector::render(
        &Selector::load(&p.join(selector::DIR), "retry").unwrap(),
        &s,
    );
    assert!(text.contains("empty"), "{text}");
    // a slice whose only selector is empty owns nothing, and the cake still ices
    let lock = iced(p, &plan(&[(&["retry"], &[]), (&[], &["src/**"])], &[]));
    assert_eq!(lock.steps[0].tree, git(p, &["rev-parse", "main^{tree}"]));
    assert_eq!(lock.selectors.len(), 1);
    assert_eq!(lock.selectors[0].lines, 0);
    assert!(lock.selectors[0].spans.is_empty());

    // it finds an item, but none of the item's lines changed
    let d = repo(&[(
        "src/lib.rs",
        Some(LIB_BASE),
        Some(&LIB_BASE.replace("    1\n", "    7\n")),
    )]);
    let p = d.path();
    selectors(p, &[("retry", &sel("retry", "both", "rust", RETRY))]);
    let s = select(p, "retry");
    assert_eq!(s.resolution.spans, ["src/lib.rs:-5-7", "src/lib.rs:+5-7"]);
    assert!(s.is_empty());
    iced(p, &plan(&[(&["retry"], &[]), (&[], &["src/**"])], &[]));
}

#[test]
fn a_selector_beats_a_path_and_a_glob_and_contests_a_line_or_hunk_claim() {
    let d = lib_repo();
    let p = d.path();
    selectors(
        p,
        &[
            ("retry", &sel("retry", "both", "rust", RETRY)),
            ("retry-too", &sel("retry-too", "after", "rust", RETRY)),
        ],
    );
    let owner_of = |plan: &str| -> Vec<(String, String)> {
        let lock = iced(p, plan);
        assert_eq!(lock.final_tree, git(p, &["rev-parse", "wip^{tree}"]));
        // s1's step holds exactly the selector's lines: retry_budget is the wip's, the rest the base's
        let f = blob(p, &lock.steps[0].tree, "src/lib.rs");
        vec![("s1".into(), f)]
    };
    let after_s1 = LIB_BASE.replace("    n * 2\n", "    let cap = 5;\n    n.min(cap)\n");
    // a glob in a later slice
    assert_eq!(
        owner_of(&plan(&[(&["retry"], &[]), (&[], &["src/**"])], &[]))[0].1,
        after_s1.trim_end()
    );
    // an exact path, in an earlier slice
    let lock = iced(p, &plan(&[(&[], &["src/lib.rs"]), (&["retry"], &[])], &[]));
    let s1 = blob(p, &lock.steps[0].tree, "src/lib.rs");
    assert!(
        s1.contains("    10") && s1.contains("n * 2") && !s1.contains("n.min"),
        "{s1}"
    );
    // the fridge's glob, too
    iced(p, &plan(&[(&["retry"], &[])], &["**"]));

    // a line selector on one of its lines: contested, whatever the order
    for plan in [
        plan(
            &[(&["retry"], &[]), (&[], &["src/lib.rs:+6", "src/**"])],
            &[],
        ),
        plan(
            &[(&[], &["src/lib.rs:+6", "src/**"]), (&["retry"], &[])],
            &[],
        ),
    ] {
        let why = problems(p, &plan);
        assert!(
            why.iter()
                .any(|w| w.starts_with("contested: src/lib.rs:+6 in src/lib.rs#")),
            "{why:?}"
        );
    }
    // its hunk by id: every line of the hunk is contested
    let us = units(p, "main", "wip").unwrap();
    let hunk = us.iter().find(|u| u.body.contains("n.min(cap)")).unwrap();
    let why = problems(
        p,
        &plan(
            &[
                (&["retry"], &[]),
                (&[], &[&format!("src/lib.rs#{}", hunk.id), "src/**"]),
            ],
            &[],
        ),
    );
    assert_eq!(
        why,
        [format!(
            "contested: src/lib.rs#{} claimed by s1, s2",
            hunk.id
        )]
    );
    // two selectors on the same lines, in two slices
    let why = problems(
        p,
        &plan(&[(&["retry"], &[]), (&["retry-too"], &["src/**"])], &[]),
    );
    assert!(
        why.iter()
            .any(|w| w.contains("src/lib.rs:+6-7 in src/lib.rs#")
                && w.ends_with("claimed by s1, s2")),
        "{why:?}"
    );
    // one slice claiming a line twice (a selector and a line selector) is no contest
    iced(
        p,
        &plan(&[(&["retry"], &["src/lib.rs:+6"]), (&[], &["src/**"])], &[]),
    );
    // a selector does not let a slice serve what `[fridge] never` names
    let never =
        plan(&[(&["retry"], &[]), (&[], &["src/**"])], &[]) + "never = [\"src/lib.rs~n.min\"]\n";
    let why = problems(p, &never);
    assert!(
        why.iter().any(|w| w.starts_with("s1: carries src/lib.rs#")),
        "{why:?}"
    );
}

#[test]
fn a_text_selector_takes_every_line_of_its_hunk_or_none() {
    let d = lib_repo();
    let p = d.path();
    let us = units(p, "main", "wip").unwrap();
    let hunk = us.iter().find(|u| u.body.contains("n.min(cap)")).unwrap();
    assert!(claims("src/lib.rs~n.min", hunk));
    assert!(!claims("src/lib.rs~nowhere", hunk));
    assert!(!claims("src/other.rs~n.min", hunk));
    let other = us.iter().find(|u| u.body.contains("    30")).unwrap();
    assert!(!claims("src/lib.rs~n.min", other));

    // the whole hunk (-6 +6 +7) goes with the text, over the glob; the other hunks do not
    let lock = iced(p, &plan(&[(&[], &["src/lib.rs~n.min"]), (&[], &["src/**"])], &[]));
    let s1 = blob(p, &lock.steps[0].tree, "src/lib.rs");
    assert!(
        s1.contains("let cap = 5;") && s1.contains("n.min(cap)") && !s1.contains("n * 2"),
        "{s1}"
    );
    assert!(!s1.contains("    10") && !s1.contains("    30"), "{s1}");

    // the same text in two slices: every line of the hunk is contested
    let why = problems(
        p,
        &plan(
            &[(&[], &["src/lib.rs~n.min"]), (&[], &["src/lib.rs~n.min", "src/**"])],
            &[],
        ),
    );
    assert!(
        why.iter().any(|w| w.starts_with("contested: ") && w.ends_with("claimed by s1, s2")),
        "{why:?}"
    );
}

#[test]
fn ice_stays_exact_with_selectors_mixed_into_a_real_plan() {
    let guide_base =
        "# Guide\n\nIntro.\n\n## Retries\n\nRetries are unbounded.\n\n## Other\n\nOther text.\n";
    let guide_wip = "# Guide\n\nIntro, longer.\n\n## Retries\n\nRetries are bounded by the budget.\n\n## Other\n\nOther text, edited.\n";
    let cargo_base =
        "[package]\nname = \"x\"\nversion = \"0.1.0\"\n\n[dependencies]\nanyhow = \"1\"\n";
    let cargo_wip = "[package]\nname = \"x\"\nversion = \"0.2.0\"\n\n[dependencies]\nanyhow = \"1\"\nserde = \"1\"\n";
    let d = repo(&[
        ("src/lib.rs", Some(LIB_BASE), Some(LIB_WIP)),
        ("docs/guide.md", Some(guide_base), Some(guide_wip)),
        ("Cargo.toml", Some(cargo_base), Some(cargo_wip)),
        ("README.txt", Some("a\n"), Some("b\n")),
    ]);
    let p = d.path();
    selectors(
        p,
        &[
            ("retry", &sel("retry", "both", "rust", RETRY)),
            (
                "guide-retries",
                &sel(
                    "guide-retries",
                    "both",
                    "markdown",
                    r#"(section (atx_heading heading_content: (inline) @h) (#eq? @h "Retries")) @item"#,
                ),
            ),
            (
                "deps",
                &sel(
                    "deps",
                    "both",
                    "toml",
                    r#"(table (bare_key) @k (#eq? @k "dependencies")) @item"#,
                ),
            ),
        ],
    );
    let text = plan(
        &[
            (&["retry", "guide-retries"], &[]),
            (&["deps"], &["Cargo.toml"]),
            (&[], &["src/**", "docs/**"]),
        ],
        &["README.txt"],
    );
    let lock = iced(p, &text);
    assert_eq!(lock.final_tree, git(p, &["rev-parse", "wip^{tree}"]));
    let names: Vec<&str> = lock.selectors.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["deps", "guide-retries", "retry"]);

    // every changed line has exactly one owner
    let mut cut = Cut::parse(&text).unwrap();
    let us = units(p, "main", "wip").unwrap();
    cut = selector::attached(&cut, p, "main", "wip", Some(&us), None)
        .unwrap()
        .into_owned();
    let owned = resolve(&us, &cut).unwrap();
    let mut per_owner = std::collections::BTreeMap::<String, usize>::new();
    let mut total = 0;
    for (i, u) in us.iter().enumerate() {
        // each changed line is an atom; a unit without lines is one
        let n = lines(u).len().max(1);
        total += n;
        for j in 0..n {
            let o = match owned.split(i) {
                Some(os) => os[j].clone(),
                None => owned
                    .iter()
                    .find(|(_, ix)| ix.contains(&i))
                    .map(|(o, _)| o.clone())
                    .unwrap(),
            };
            *per_owner.entry(o).or_default() += 1;
        }
    }
    assert_eq!(per_owner.values().sum::<usize>(), total);
    assert_eq!(total, 18);
    // s1: retry_budget's 3 lines and the Retries section's 2; s2: [dependencies]'s added line by
    // its selector and the version's 2 by its path; s3 the rest of src/ and docs/; the fridge README
    assert_eq!(per_owner["s1"], 5, "{per_owner:?}");
    assert_eq!(per_owner["s2"], 3, "{per_owner:?}");
    assert_eq!(per_owner["s3"], 8, "{per_owner:?}");
    assert_eq!(per_owner["fridge"], 2, "{per_owner:?}");

    // s1's step: the selected lines applied, nothing else
    let guide = blob(p, &lock.steps[0].tree, "docs/guide.md");
    assert!(
        guide.contains("Intro.\n")
            && guide.contains("bounded by the budget")
            && guide.contains("Other text.")
            && !guide.contains("edited"),
        "{guide}"
    );
    let lib = blob(p, &lock.steps[0].tree, "src/lib.rs");
    assert!(
        lib.contains("n.min(cap)") && lib.contains("    1\n") && lib.contains("    3\n"),
        "{lib}"
    );
    assert_eq!(
        blob(p, &lock.steps[0].tree, "Cargo.toml"),
        cargo_base.trim_end()
    );
    // s2's step adds Cargo.toml's lines: all of them, by selector and by path
    assert_eq!(
        blob(p, &lock.steps[1].tree, "Cargo.toml"),
        cargo_wip.trim_end()
    );
}

#[test]
fn the_lock_records_each_resolution_and_a_second_run_reuses_it() {
    let d = lib_repo();
    let p = d.path();
    let file = sel("retry", "both", "rust", RETRY);
    selectors(p, &[("retry", &file)]);
    let text = plan(&[(&["retry"], &[]), (&[], &["src/**"])], &[]);
    let lock = iced(p, &text);
    assert_eq!(lock.selectors.len(), 1);
    let r = &lock.selectors[0];
    assert_eq!(r.name, "retry");
    assert_eq!(
        r.file_sha256,
        format!("{:x}", Sha256::digest(file.as_bytes()))
    );
    assert_eq!(r.engine, "tree-sitter");
    for v in [
        "ast-grep-core 0.51.3",
        "tree-sitter 0.27.2",
        "tree-sitter-rust 0.24.2",
    ] {
        assert!(
            r.versions.iter().any(|x| x == v),
            "{v} not in {:?}",
            r.versions
        );
    }
    assert_eq!(r.spans, ["src/lib.rs:-5-7", "src/lib.rs:+5-8"]);
    assert_eq!(r.lines, 3);
    assert_eq!(r.selected_sha256.len(), 64);
    assert_eq!(r.inputs_sha256.len(), 64);
    // the lock round-trips, and a lock without selectors writes none
    assert_eq!(Lock::parse(&lock.to_toml()).unwrap(), lock);
    assert!(lock.to_toml().contains("[[selectors]]"));
    let plain = iced(p, &plan(&[(&[], &["src/**"])], &[]));
    assert!(plain.selectors.is_empty() && !plain.to_toml().contains("selectors"));

    // a second run with nothing changed reuses the recorded spans: a cache hit
    let s = Selector::load(&p.join(selector::DIR), "retry").unwrap();
    let us = units(p, "main", "wip").unwrap();
    let again = selector::resolve(p, "main", "wip", &us, &s, Some(r)).unwrap();
    assert!(again.cached);
    assert_eq!(&again.resolution, r);
    // ... reused, not recomputed: spans planted in the record come back as they are
    let mut planted = r.clone();
    planted.spans = vec!["src/lib.rs:+2".into()];
    let hit = selector::resolve(p, "main", "wip", &us, &s, Some(&planted)).unwrap();
    assert!(hit.cached);
    assert_eq!(hit.resolution.spans, ["src/lib.rs:+2"]);
    assert_eq!(hit.lines(), ["src/lib.rs:+2"]);
    // through the plan, with the lock as the cache
    let cut = Cut::parse(&text).unwrap();
    let attached = selector::attached(&cut, p, "main", "wip", None, Some(&lock)).unwrap();
    assert!(attached.selections["retry"].cached);
    let attached = selector::attached(&cut, p, "main", "wip", None, None).unwrap();
    assert!(!attached.selections["retry"].cached);

    // an edited selector file is a miss
    selectors(p, &[("retry", &sel("retry", "after", "rust", RETRY))]);
    let s2 = Selector::load(&p.join(selector::DIR), "retry").unwrap();
    let miss = selector::resolve(p, "main", "wip", &us, &s2, Some(r)).unwrap();
    assert!(!miss.cached);
    assert_eq!(miss.resolution.spans, ["src/lib.rs:+5-8"]);
    // and ice --check finds the lock stale: the resolution changed
    let now = iced(p, &text);
    let why = stale(&lock, &now);
    assert!(why.iter().any(|w| w.contains("selector retry")), "{why:?}");
    assert!(stale(&now, &iced(p, &text)).is_empty());

    // a searched file that changed is a miss
    selectors(p, &[("retry", &file)]);
    std::fs::write(
        p.join("src/lib.rs"),
        LIB_WIP.replace("let cap = 5;", "let cap = 6;"),
    )
    .unwrap();
    git(p, &["commit", "-qam", "amend"]);
    let us = units(p, "main", "wip").unwrap();
    let moved = selector::resolve(p, "main", "wip", &us, &s, Some(r)).unwrap();
    assert!(!moved.cached);
    assert_eq!(moved.resolution.spans, r.spans);
    assert_ne!(moved.resolution.selected_sha256, r.selected_sha256);
}

#[test]
fn cake_select_prints_the_spans_and_each_changed_line() {
    let d = lib_repo();
    let p = d.path();
    selectors(p, &[("retry", &sel("retry", "both", "rust", RETRY))]);
    let s = Selector::load(&p.join(selector::DIR), "retry").unwrap();
    let text = selector::render(&s, &select(p, "retry"));
    let got: Vec<&str> = text.lines().collect();
    assert!(
        got[0].starts_with("retry: 3 changed lines in 2 spans"),
        "{text}"
    );
    assert!(got[0].contains(&RECORD[..12]), "{text}");
    assert_eq!(
        &got[1..],
        [
            "span src/lib.rs:-5-7",
            "span src/lib.rs:+5-8",
            "src/lib.rs:-6\t    n * 2",
            "src/lib.rs:+6\t    let cap = 5;",
            "src/lib.rs:+7\t    n.min(cap)",
        ]
    );
}

#[test]
fn each_language_finds_its_items() {
    let spans =
        |lang: Lang, query: &str, src: &str| selector::find_spans(lang, query, src).unwrap();
    // Rust, and a node that ends at the start of a line ends on the line before
    assert_eq!(spans(Lang::Rust, RETRY, LIB_WIP), [(5, 8)]);
    assert_eq!(
        spans(
            Lang::TypeScript,
            r#"(function_declaration name: (identifier) @n (#eq? @n "retryBudget")) @item"#,
            "export function keep() {\n  return 1;\n}\n\nexport function retryBudget(n: number): number {\n  return Math.min(n, 5);\n}\n",
        ),
        [(5, 7)]
    );
    assert_eq!(
        spans(
            Lang::Tsx,
            "(jsx_element) @item",
            "export const App = () => (\n  <div>\n    hi\n  </div>\n);\n",
        ),
        [(2, 4)]
    );
    assert_eq!(
        spans(
            Lang::Python,
            r#"(function_definition name: (identifier) @n (#eq? @n "retry_budget")) @item"#,
            "def keep():\n    return 1\n\n\ndef retry_budget(n):\n    return min(n, 5)\n",
        ),
        [(5, 6)]
    );
    assert_eq!(
        spans(
            Lang::Nix,
            r#"(binding attrpath: (attrpath attr: (identifier) @n) (#eq? @n "retry")) @item"#,
            "{\n  keep = 1;\n  retry = {\n    budget = 5;\n  };\n}\n",
        ),
        [(3, 5)]
    );
    assert_eq!(
        spans(
            Lang::Markdown,
            r#"(section (atx_heading heading_content: (inline) @h) (#eq? @h "Retries")) @item"#,
            "# Guide\n\nIntro.\n\n## Retries\n\nRetries are unbounded.\n\n## Other\n\nOther text.\n",
        ),
        [(5, 8)]
    );
    assert_eq!(
        spans(
            Lang::Toml,
            r#"(table (bare_key) @k (#eq? @k "dependencies")) @item"#,
            "[package]\nname = \"x\"\n\n[dependencies]\nanyhow = \"1\"\n",
        ),
        [(4, 5)]
    );
    // nested matches are one span; two apart stay two
    assert_eq!(
        spans(
            Lang::Rust,
            "(function_item) @item",
            "fn a() {\n    fn b() {}\n}\n\nfn c() {}\n",
        ),
        [(1, 3), (5, 5)]
    );
    // a language is known by its name and its files' extensions
    assert_eq!(Lang::parse("typescript"), Some(Lang::TypeScript));
    assert_eq!(Lang::parse("go"), None);
    assert!(Lang::Rust.has("src/lib.rs") && !Lang::Rust.has("src/lib.rsx"));
    assert!(Lang::Markdown.has("docs/a.md") && Lang::Toml.has("Cargo.toml"));
    assert!(
        Lang::TypeScript.has("a.ts") && !Lang::TypeScript.has("a.tsx") && Lang::Tsx.has("a.tsx")
    );
    assert!(Lang::Python.has("a.py") && Lang::Nix.has("flake.nix"));
}

#[test]
fn the_recorded_versions_are_the_locked_ones() {
    let lock =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../Cargo.lock")).unwrap();
    for (name, version) in selector::VERSIONS {
        assert!(
            lock.contains(&format!("name = \"{name}\"\nversion = \"{version}\"\n")),
            "Cargo.lock does not lock {name} {version}: update selector::VERSIONS"
        );
    }
    for c in [
        "ast-grep-core",
        "tree-sitter",
        "tree-sitter-rust",
        "tree-sitter-typescript",
        "tree-sitter-python",
        "tree-sitter-nix",
        "tree-sitter-md",
        "tree-sitter-toml-ng",
    ] {
        assert!(
            selector::VERSIONS.iter().any(|(n, _)| *n == c),
            "{c} is not in VERSIONS"
        );
    }
}
