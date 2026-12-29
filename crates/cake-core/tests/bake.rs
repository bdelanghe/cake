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
    [[slice]]\nid = '01-a'\ntake = ['a.rs']\n\
    [[slice]]\nid = '02-b'\ntake = ['b.rs']\n\
    [fridge]\ntake = ['notes.md']\n";

fn baked(p: &Path, plan: &str) -> Vec<cake_core::bake::Baked> {
    let cut = Cut::parse(plan).unwrap();
    let lock = ice(p, "main", "wip", plan, &cut).unwrap();
    bake(
        p,
        "main",
        "wip",
        &cut,
        &lock,
        |id| format!("pr/{id}"),
        None,
        None,
    )
    .unwrap()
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
        "01-a\n\nCake-Slice: 01-a",
        "no intent record: the subject is the slice id (held, never served)"
    );
    assert_eq!(
        out(p, &["log", "-1", "--format=%B", &b[1].commit]),
        "02-b\n\nCake-Slice: 02-b"
    );
    // the wip's author and committer, at the base's date
    let log = |format: &str, c: &str| out(p, &["log", "-1", format, c]);
    let who = "--format=%an %ae %cn %ce";
    assert_eq!(log(who, &b[1].commit), log(who, "wip"));
    let when = "--format=%ad %cd";
    let base = log("--format=%cd %cd", "main");
    assert_eq!(log(when, &b[0].commit), base);
    assert_eq!(log(when, &b[1].commit), base);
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
fn a_slice_commit_message_is_its_intent_records_summary_and_detail() {
    let d = repo();
    let p = d.path();
    std::fs::write(
        p.join(".qual"),
        r#"{"metabox":"1","type":"annotation","subject":"a.rs","issuer":"seat:t","created_at":"2026-12-02T00:00:00Z","id":"i1","body":{"kind":"intent","summary":"feat(a): a","detail":"because a."}}"#.to_string() + "\n",
    )
    .unwrap();
    out(p, &["add", "-A"]);
    out(p, &["commit", "-q", "--amend", "--no-edit"]);
    let plan = PLAN.replace("take = ['notes.md']", "take = ['notes.md']\nnever = ['.qual']");
    let b = baked(p, &plan);
    assert_eq!(
        out(p, &["log", "-1", "--format=%B", &b[0].commit]),
        "feat(a): a\n\nbecause a.\n\nCake-Slice: 01-a"
    );
    assert_eq!(
        out(p, &["log", "-1", "--format=%B", &b[1].commit]),
        "02-b\n\nCake-Slice: 02-b"
    );
}

/// A record kept beside the one file it is about (`a.rs.qual`) is read as one in `.qual` is.
#[test]
fn a_slice_commit_message_is_read_from_a_files_own_records_too() {
    let d = repo();
    let p = d.path();
    std::fs::write(
        p.join("a.rs.qual"),
        r#"{"metabox":"1","type":"annotation","subject":"a.rs","issuer":"seat:t","created_at":"2026-12-02T00:00:00Z","id":"i1","body":{"kind":"intent","summary":"feat(a): a","detail":"because a.","tags":["slice:01-a","change:feat"]}}"#.to_string() + "\n",
    )
    .unwrap();
    out(p, &["add", "-A"]);
    out(p, &["commit", "-q", "--amend", "--no-edit"]);
    let b = baked(p, &PLAN.replace("take = ['a.rs']", "take = ['a.rs', 'a.rs.qual']"));
    assert_eq!(
        out(p, &["log", "-1", "--format=%B", &b[0].commit]),
        "feat(a): a\n\nbecause a.\n\nCake-Slice: 01-a"
    );
    // the record is the claim, not the change that is held against it
    let units = cake_core::tree::units(p, &b[0].parent, &b[0].commit).unwrap();
    let changed = cake_core::change::changed(&units);
    assert!(!changed.is_empty() && changed.iter().all(|c| c.path == "a.rs"), "{changed:?}");
}

/// The name `<file>.qual` proves nothing: only one changed in annotations alone is left out of the
/// change, and the PR body names the files the proof looks at. A name git quotes is read too.
#[test]
fn a_files_own_qual_is_left_out_only_when_it_changes_records_alone() {
    let d = repo();
    let p = d.path();
    let record = |id: &str, summary: &str| {
        format!(
            r#"{{"metabox":"1","type":"annotation","subject":"a.rs","issuer":"seat:t","created_at":"2026-12-02T00:00:00Z","id":"{id}","body":{{"kind":"intent","summary":"{summary}","tags":["slice:01-a"]}}}}"#
        ) + "\n"
    };
    std::fs::write(p.join("café.qual"), record("i1", "feat(a): a")).unwrap();
    std::fs::write(p.join("mixed.qual"), record("i2", "more") + "ACGT 30\n").unwrap();
    std::fs::write(p.join("reads.qual"), "30 31 32\n").unwrap();
    out(p, &["add", "-A"]);
    out(p, &["commit", "-q", "--amend", "--no-edit"]);
    let files = "take = ['a.rs', 'café.qual', 'mixed.qual', 'reads.qual']";
    let b = baked(p, &PLAN.replace("take = ['a.rs']", files));

    let units = cake_core::tree::units(p, &b[0].parent, &b[0].commit).unwrap();
    let mut proven: Vec<String> =
        cake_core::change::changed(&units).into_iter().map(|c| c.path).collect();
    proven.dedup();
    assert_eq!(proven, ["a.rs", "mixed.qual", "reads.qual"]);

    let steps = [("01-a".to_string(), out(p, &["rev-parse", &format!("{}^{{tree}}", b[0].commit)]))];
    let facts = cake_core::derive::facts(p, "main", "wip", &steps).unwrap();
    let place = cake_core::derive::Place { n: 1, m: 1, into: "main".into(), above: None };
    let records = cake_core::qual::read(p, "wip").unwrap();
    assert!(records.iter().any(|r| r.id == "i1"), "{records:?}");
    let f = cake_core::qual::render("01-a", &[], &Default::default(), &facts[0], &place, &records).unwrap();
    assert!(f.body.contains("Touches `a.rs`, `mixed.qual` and `reads.qual`."), "{}", f.body);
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
    // only the top slice changes (it takes the fridge's file too): only its branch moves
    let changed = baked(
        p,
        &PLAN
            .replace("take = ['b.rs']", "take = ['b.rs', 'notes.md']")
            .replace("take = ['notes.md']", "take = []"),
    );
    let states: Vec<&str> = changed.iter().map(|b| b.state()).collect();
    assert_eq!(states, ["same", "moves"]);
}

#[test]
fn a_wip_commit_that_leaves_a_slice_alone_leaves_its_commit_id_alone() {
    let d = repo();
    let p = d.path();
    apply(p, &baked(p, PLAN)).unwrap();
    // later: the top slice changes, and so does the fridge's file; the bottom slice does not
    std::fs::write(p.join("b.rs"), "b\nmore\n").unwrap();
    std::fs::write(p.join("notes.md"), "n\nmore\n").unwrap();
    out(p, &["add", "-A"]);
    let o = Command::new("git")
        .args(["commit", "-q", "--amend", "--no-edit"])
        .arg("--date=@2000000000 +0000")
        .current_dir(p)
        .env("GIT_COMMITTER_DATE", "@2000000000 +0000")
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let states: Vec<&str> = baked(p, PLAN).iter().map(|b| b.state()).collect();
    assert_eq!(states, ["same", "moves"]);
}

#[test]
fn a_slice_on_the_trunk_bakes_on_the_base_with_only_its_own_hunks() {
    let d = repo();
    let p = d.path();
    let main = out(p, &["rev-parse", "main"]);
    let plan = PLAN.replace("id = '02-b'", "id = '02-b'\nbase = 'main'");
    let b = baked(p, &plan);
    // both stand on main: two independent PRs, not a stack
    assert_eq!(b[0].parent, main);
    assert_eq!(b[1].parent, main);
    let files = |c: &str| out(p, &["ls-tree", "--name-only", c]);
    assert_eq!(files(&b[0].commit), "README\na.rs");
    assert_eq!(files(&b[1].commit), "README\nb.rs", "b without a's hunks");
    // in either order of the plan: the same trees
    let swapped = "[meta]\nbase = 'main'\nhead_prefix = 'pr/'\n\
        [[slice]]\nid = '02-b'\ntitle = 'feat(b): b'\nbase = 'main'\ntake = ['b.rs']\n\
        [[slice]]\nid = '01-a'\ntitle = 'feat(a): a'\nprose = \"## Why\\nbecause a.\"\nbase = 'main'\ntake = ['a.rs']\n\
        [fridge]\ntake = ['notes.md']\n";
    let c = baked(p, swapped);
    assert_eq!(c[0].tree, b[1].tree);
    assert_eq!(c[1].tree, b[0].tree);
}

/// main: README; wip: one commit with a two-crate workspace (a, b) and its lock.
fn workspace(a_needs_b: bool) -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    out(p, &["init", "-q", "-b", "main"]);
    out(p, &["config", "user.email", "me@x"]);
    out(p, &["config", "user.name", "me"]);
    std::fs::write(p.join("README"), "r\n").unwrap();
    out(p, &["add", "-A"]);
    out(p, &["commit", "-qm", "base"]);
    out(p, &["checkout", "-qb", "wip"]);
    std::fs::write(
        p.join("Cargo.toml"),
        "[workspace]\nmembers = [\n    \"crates/a\",\n    \"crates/b\",\n]\nresolver = \"2\"\n",
    )
    .unwrap();
    for c in ["a", "b"] {
        std::fs::create_dir_all(p.join(format!("crates/{c}/src"))).unwrap();
        let dep = if c == "a" && a_needs_b {
            "\n[dependencies]\nb = { path = \"../b\" }\n"
        } else {
            ""
        };
        std::fs::write(
            p.join(format!("crates/{c}/Cargo.toml")),
            format!("[package]\nname = \"{c}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{dep}"),
        )
        .unwrap();
        std::fs::write(p.join(format!("crates/{c}/src/lib.rs")), "").unwrap();
    }
    let o = Command::new("cargo")
        .args(["generate-lockfile", "--offline"])
        .current_dir(p)
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    out(p, &["add", "-A"]);
    out(p, &["commit", "-qm", "wip: the workspace"]);
    d
}

const WS_PLAN: &str = "[meta]\nbase = 'main'\n\
    [[slice]]\nid = 'a'\ntitle = 'a'\ntake = ['Cargo.toml', 'Cargo.lock', 'crates/a/**']\n\
    [[slice]]\nid = 'b'\ntitle = 'b'\ntake = ['crates/b/**']\n\
    [fridge]\ntake = ['README']\n";

#[test]
fn each_slice_gets_a_workspace_of_the_crates_it_has_and_a_pruned_lock() {
    let d = workspace(false);
    let p = d.path();
    let b = baked(p, WS_PLAN);
    assert_eq!(b[0].dropped, ["crates/b"]);
    let toml = out(p, &["show", &format!("{}:Cargo.toml", b[0].commit)]);
    assert!(
        toml.contains("\"crates/a\"") && !toml.contains("\"crates/b\""),
        "{toml}"
    );
    let lock = out(p, &["show", &format!("{}:Cargo.lock", b[0].commit)]);
    assert!(
        lock.contains("name = \"a\"") && !lock.contains("name = \"b\""),
        "{lock}"
    );
    // the top slice has every crate: the wip's own workspace and lock
    assert!(b[1].dropped.is_empty());
    assert_eq!(
        out(
            p,
            &[
                "diff",
                "--name-only",
                &b[1].commit,
                "wip",
                "--",
                "Cargo.toml",
                "Cargo.lock"
            ]
        ),
        ""
    );
    // and it is the same every time
    assert_eq!(
        baked(p, WS_PLAN)
            .iter()
            .map(|x| &x.commit)
            .collect::<Vec<_>>(),
        b.iter().map(|x| &x.commit).collect::<Vec<_>>()
    );
}

/// A slice that has every workspace member still gets a lock pruned to what its own manifests
/// use: the wip's lock says `b` depends on `c`, but the slice has `b` without that dependency, so
/// the wip's whole lock would make `cargo --locked` refuse the slice tree.
#[test]
fn a_slice_with_every_member_but_not_every_dependency_edge_gets_a_pruned_lock() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    out(p, &["init", "-q", "-b", "main"]);
    out(p, &["config", "user.email", "me@x"]);
    out(p, &["config", "user.name", "me"]);
    std::fs::write(p.join("README"), "r\n").unwrap();
    std::fs::write(
        p.join("Cargo.toml"),
        "[workspace]\nmembers = [\n    \"crates/b\",\n    \"crates/c\",\n]\nresolver = \"2\"\n",
    )
    .unwrap();
    for c in ["b", "c"] {
        std::fs::create_dir_all(p.join(format!("crates/{c}/src"))).unwrap();
        std::fs::write(
            p.join(format!("crates/{c}/Cargo.toml")),
            format!("[package]\nname = \"{c}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
        )
        .unwrap();
        std::fs::write(p.join(format!("crates/{c}/src/lib.rs")), "").unwrap();
    }
    let lock = |p: &Path| {
        let o = Command::new("cargo")
            .args(["generate-lockfile", "--offline"])
            .current_dir(p)
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    };
    lock(p);
    out(p, &["add", "-A"]);
    out(p, &["commit", "-qm", "base"]);
    out(p, &["checkout", "-qb", "wip"]);
    std::fs::write(p.join("README"), "r2\n").unwrap();
    std::fs::write(
        p.join("crates/b/Cargo.toml"),
        "[package]\nname = \"b\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
         [dependencies]\nc = { path = \"../c\" }\n",
    )
    .unwrap();
    lock(p);
    out(p, &["add", "-A"]);
    out(p, &["commit", "-qm", "wip: b uses c"]);
    let plan = "[meta]\nbase = 'main'\n\
        [[slice]]\nid = 'readme'\ntitle = 'readme'\ntake = ['README']\n\
        [fridge]\ntake = ['crates/b/Cargo.toml', 'Cargo.lock']\n";
    let b = baked(p, plan);
    assert!(b[0].dropped.is_empty(), "every member is in the slice");
    let lock_text = out(p, &["show", &format!("{}:Cargo.lock", b[0].commit)]);
    let b_section = lock_text
        .split("[[package]]")
        .find(|s| s.contains("name = \"b\""))
        .unwrap();
    assert!(
        !b_section.contains("dependencies"),
        "the slice's b has no dependency on c, so its lock must not say so:\n{lock_text}"
    );
}

#[test]
fn a_slice_whose_workspace_does_not_load_or_whose_gate_fails_is_refused() {
    // a needs b by path, but b comes in the slice above: a's workspace cannot load
    let d = workspace(true);
    let p = d.path();
    let cut = Cut::parse(WS_PLAN).unwrap();
    let lock = ice(p, "main", "wip", WS_PLAN, &cut).unwrap();
    let e = bake(
        p,
        "main",
        "wip",
        &cut,
        &lock,
        |id| id.to_string(),
        None,
        None,
    )
    .unwrap_err();
    assert!(
        format!("{e:#}").contains("a: its tree does not build"),
        "{e:#}"
    );
    // a gate runs in each slice's tree
    let d = workspace(false);
    let p = d.path();
    let lock = ice(p, "main", "wip", WS_PLAN, &cut).unwrap();
    let e = bake(
        p,
        "main",
        "wip",
        &cut,
        &lock,
        |id| id.to_string(),
        Some("test -d crates/b"),
        None,
    )
    .unwrap_err();
    assert!(
        format!("{e:#}").contains("a: its tree does not build"),
        "{e:#}"
    );
    assert!(
        bake(
            p,
            "main",
            "wip",
            &cut,
            &lock,
            |id| id.to_string(),
            Some("test -d crates/a"),
            None
        )
        .is_ok()
    );
}

#[test]
fn only_bakes_a_slice_and_what_is_below_it_and_ignores_a_broken_slice_above() {
    // a needs b: b comes later, so a cannot build; with --only b... first, a slice that builds alone
    let d = workspace(false);
    let p = d.path();
    let cut = Cut::parse(WS_PLAN).unwrap();
    let lock = ice(p, "main", "wip", WS_PLAN, &cut).unwrap();
    let only_a = bake(
        p,
        "main",
        "wip",
        &cut,
        &lock,
        |id| id.to_string(),
        None,
        Some("a"),
    )
    .unwrap();
    assert_eq!(only_a.len(), 1);
    assert_eq!(
        only_a[0].commit,
        baked(p, WS_PLAN)[0].commit,
        "the same commit as a full bake"
    );
    // the top slice's gate fails, but --only a never bakes it
    assert!(
        bake(
            p,
            "main",
            "wip",
            &cut,
            &lock,
            |id| id.to_string(),
            Some("test ! -d crates/b"),
            Some("a")
        )
        .is_ok()
    );
    assert!(
        bake(
            p,
            "main",
            "wip",
            &cut,
            &lock,
            |id| id.to_string(),
            None,
            Some("nope")
        )
        .is_err()
    );
}

#[test]
fn without_only_the_broken_slice_above_is_refused() {
    let d = workspace(false);
    let p = d.path();
    let cut = Cut::parse(WS_PLAN).unwrap();
    let lock = ice(p, "main", "wip", WS_PLAN, &cut).unwrap();
    // the gate passes on a (no crates/b) and fails on b
    let e = bake(
        p,
        "main",
        "wip",
        &cut,
        &lock,
        |id| id.to_string(),
        Some("test ! -d crates/b"),
        None,
    )
    .unwrap_err();
    assert!(
        format!("{e:#}").contains("b: its tree does not build"),
        "{e:#}"
    );
}

#[test]
fn the_gate_runs_in_a_tree_with_no_cargo_workspace() {
    // repo() has no Cargo.toml: nothing to derive, but the gate still decides
    let d = repo();
    let p = d.path();
    let cut = Cut::parse(PLAN).unwrap();
    let lock = ice(p, "main", "wip", PLAN, &cut).unwrap();
    let gated = |g: &str| {
        bake(
            p,
            "main",
            "wip",
            &cut,
            &lock,
            |id| id.to_string(),
            Some(g),
            None,
        )
    };
    let e = gated("test -f b.rs").unwrap_err();
    assert!(
        format!("{e:#}").contains("01-a: its tree does not build"),
        "{e:#}"
    );
    assert!(!format!("{e:#}").contains("02-b"), "{e:#}");
    assert!(gated("test -f a.rs").is_ok());
}

/// The quick-check gate: one command per line, run in order in each slice's tree. A slice whose
/// tree fails a check (a format diff, here a command that exits non-zero) is refused, the message
/// names the slice and the exact command, and the slice after it is not reached.
#[test]
fn a_multi_command_gate_names_the_failing_slice_and_command() {
    let d = repo();
    let p = d.path();
    let cut = Cut::parse(PLAN).unwrap();
    let lock = ice(p, "main", "wip", PLAN, &cut).unwrap();
    let gated = |g: &str| {
        bake(p, "main", "wip", &cut, &lock, |id| id.to_string(), Some(g), None)
    };
    // clean: every command passes in every slice
    assert!(gated("test -f a.rs\ntrue\n").is_ok());
    // a "fmt diff" only slice 02-b carries: the check is the second command, and it is the one named
    let e = gated("test -f a.rs\n\ntest ! -f b.rs\n").unwrap_err();
    let m = format!("{e:#}");
    assert!(m.contains("1 of 2") || m.contains("02-b"), "{m}");
    assert!(m.contains("02-b"), "{m}");
    assert!(m.contains("gate `test ! -f b.rs`"), "{m}");
    assert!(!m.contains("01-a"), "{m}");
}

/// A check that hangs is killed at the deadline and named, not waited on.
#[test]
fn a_gate_command_that_hangs_is_killed_and_named() {
    let d = repo();
    let p = d.path();
    let cut = Cut::parse(PLAN).unwrap();
    let lock = ice(p, "main", "wip", PLAN, &cut).unwrap();
    // SAFETY: only this test touches the variable, and the other gate tests finish in milliseconds
    unsafe { std::env::set_var("CAKE_GATE_TIMEOUT", "2") };
    let t = std::time::Instant::now();
    let e = bake(
        p,
        "main",
        "wip",
        &cut,
        &lock,
        |id| id.to_string(),
        Some("sleep 60"),
        None,
    )
    .unwrap_err();
    unsafe { std::env::remove_var("CAKE_GATE_TIMEOUT") };
    let m = format!("{e:#}");
    assert!(
        m.contains("gate `sleep 60`") && m.contains("timed out after 2s"),
        "{m}"
    );
    assert!(t.elapsed().as_secs() < 30);
}

/// A slice can be a whole commit: ordered commits that edit the same lines again cannot be cut
/// from the final diff by hunk, but each commit's tree is already its slice.
#[test]
fn slices_that_are_commits_bake_to_exactly_those_trees_in_order() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    out(p, &["init", "-q", "-b", "main"]);
    out(p, &["config", "user.email", "me@x"]);
    out(p, &["config", "user.name", "me"]);
    std::fs::write(p.join("f"), "a\n").unwrap();
    out(p, &["add", "-A"]);
    out(p, &["commit", "-qm", "base"]);
    out(p, &["checkout", "-qb", "wip"]);
    let mut commits = vec![];
    for (i, text) in ["a\nb\n", "a\nb\nc\n", "a\nB\nc\n"].iter().enumerate() {
        std::fs::write(p.join("f"), text).unwrap();
        out(p, &["commit", "-qam", &format!("step {i}")]);
        commits.push(out(p, &["rev-parse", "HEAD"]));
    }
    let plan = format!(
        "[meta]\nbase = 'main'\n[[slice]]\nid = 'one'\ntitle = 'one'\ncommit = '{}'\n[[slice]]\nid = 'two'\ntitle = 'two'\ncommit = '{}'\n[[slice]]\nid = 'three'\ntitle = 'three'\ncommit = '{}'\n[fridge]\ntake = []\n",
        commits[0], commits[1], commits[2]
    );
    let cut = Cut::parse(&plan).unwrap();
    let lock = ice(p, "main", "wip", &plan, &cut).unwrap();
    let b = bake(
        p,
        "main",
        "wip",
        &cut,
        &lock,
        |id| id.to_string(),
        None,
        None,
    )
    .unwrap();
    for (i, c) in commits.iter().enumerate() {
        assert_eq!(b[i].tree, out(p, &["rev-parse", &format!("{c}^{{tree}}")]));
    }
    assert_eq!(b[0].parent, out(p, &["rev-parse", "main"]));
    assert_eq!(b[1].parent, b[0].commit);
    assert_eq!(b[2].parent, b[1].commit);
    // out of order, or not reaching the wip: refused, named
    let swapped = plan
        .replace(&commits[0], "X")
        .replace(&commits[1], &commits[0])
        .replace("X", &commits[1]);
    let e = ice(p, "main", "wip", &swapped, &Cut::parse(&swapped).unwrap()).unwrap_err();
    assert!(e.iter().any(|x| x.contains("does not come after")), "{e:?}");
    let short = format!(
        "[meta]\nbase = 'main'\n[[slice]]\nid = 'one'\ntitle = 'one'\ncommit = '{}'\n[fridge]\ntake = []\n",
        commits[0]
    );
    let e = ice(p, "main", "wip", &short, &Cut::parse(&short).unwrap()).unwrap_err();
    assert!(
        e.iter().any(|x| x.contains("every commit must be a slice")),
        "{e:?}"
    );
}

/// A repo whose wip is the given commits on main, each `(files, message)`; their ids in order.
fn commits_repo(steps: &[&[(&str, &str)]]) -> (tempfile::TempDir, Vec<String>) {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    out(p, &["init", "-q", "-b", "main"]);
    out(p, &["config", "user.email", "me@x"]);
    out(p, &["config", "user.name", "me"]);
    std::fs::write(p.join("README"), "r\n").unwrap();
    out(p, &["add", "-A"]);
    out(p, &["commit", "-qm", "base"]);
    out(p, &["checkout", "-qb", "wip"]);
    let mut ids = vec![];
    for (i, files) in steps.iter().enumerate() {
        for (f, t) in *files {
            if let Some(dir) = Path::new(f).parent() {
                std::fs::create_dir_all(p.join(dir)).unwrap();
            }
            std::fs::write(p.join(f), t).unwrap();
        }
        out(p, &["add", "-A"]);
        out(p, &["commit", "-qm", &format!("step {i}")]);
        ids.push(out(p, &["rev-parse", "HEAD"]));
    }
    (d, ids)
}

fn commit_plan(ids: &[String], fridge: &str) -> String {
    let mut plan = "[meta]\nbase = 'main'\n".to_string();
    for (i, c) in ids.iter().enumerate() {
        plan += &format!("[[slice]]\nid = 's{i}'\ntitle = 's{i}'\ncommit = '{c}'\n");
    }
    plan + "[fridge]\ntake = []\n" + fridge
}

/// `[fridge] never` holds for a plan of commits: a commit that adds what no slice may serve is a
/// slice that serves it, and the cake is not iced.
#[test]
fn a_commit_that_serves_what_the_fridge_never_serves_is_not_iced() {
    let (d, ids) = commits_repo(&[&[("a.rs", "a\n")], &[("pr/record.md", "why\n")]]);
    let plan = commit_plan(&ids, "never = ['pr/**']\n");
    let e = ice(d.path(), "main", "wip", &plan, &Cut::parse(&plan).unwrap()).unwrap_err();
    assert!(
        e.iter()
            .any(|x| x.contains("s1") && x.contains("pr/record.md") && x.contains("pr/**")),
        "{e:?}"
    );
    // without the never it is iced
    let plan = commit_plan(&ids, "");
    assert!(ice(d.path(), "main", "wip", &plan, &Cut::parse(&plan).unwrap()).is_ok());
}

/// A commit that uses a name only a later commit defines does not build on its own: as for a
/// plan of hunks, `cake deps` finds it and the cake is not iced.
#[test]
fn a_commit_that_needs_a_later_commit_is_not_iced() {
    let (d, ids) = commits_repo(&[
        &[(
            "src/lib.rs",
            "mod util;\npub fn a() { util::helper_from_later(); }\n",
        )],
        &[("src/util.rs", "pub fn helper_from_later() {}\n")],
    ]);
    let plan = commit_plan(&ids, "");
    let e = ice(d.path(), "main", "wip", &plan, &Cut::parse(&plan).unwrap()).unwrap_err();
    assert!(
        e.iter()
            .any(|x| x.contains("s0") && x.contains("helper_from_later") && x.contains("s1")),
        "{e:?}"
    );
    // in the other order each commit builds: iced
    let (d, ids) = commits_repo(&[
        &[("src/util.rs", "pub fn helper_from_later() {}\n")],
        &[(
            "src/lib.rs",
            "mod util;\npub fn a() { util::helper_from_later(); }\n",
        )],
    ]);
    let plan = commit_plan(&ids, "");
    let r = ice(d.path(), "main", "wip", &plan, &Cut::parse(&plan).unwrap());
    assert!(r.is_ok(), "{:?}", r.err());
}

/// The members array of empathic/clax's root Cargo.toml (2026-11-24), comments and all.
const CLAX_ROOT: &str = "[workspace]
members = [
    \"crates/clax-bot\",
    # Patched copies of third-party crates, under names of their own
    # (docs/bazel.md, section Patched third-party crates).
    \"third_party/clax-rquickjs-sys\",
    \"third_party/clax-rquickjs-core\",
    \"crates/clax-embed\",
    \"crates/clax-fleet\",
    # The Cloudflare Worker and its SQLite VFS. The Worker ships only for
    # wasm32-unknown-unknown; natively it builds for its tests and clippy.
    \"crates/clax-worker\",
    \"crates/clax-worker/vfs\",
]
resolver = \"2\"
";

const CLAX_MEMBERS: [&str; 7] = [
    "crates/clax-bot",
    "third_party/clax-rquickjs-sys",
    "third_party/clax-rquickjs-core",
    "crates/clax-embed",
    "crates/clax-fleet",
    "crates/clax-worker",
    "crates/clax-worker/vfs",
];

fn tree_with(members: &[&str]) -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    for m in members {
        let dir = d.path().join(m);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Cargo.toml"), "").unwrap();
    }
    d
}

#[test]
fn comment_lines_in_the_members_array_are_never_dropped_when_every_member_is_present() {
    let d = tree_with(&CLAX_MEMBERS);
    let (toml, dropped) = cake_core::cargo::prune_members(CLAX_ROOT, d.path());
    assert!(dropped.is_empty(), "{dropped:?}");
    assert_eq!(toml, CLAX_ROOT, "the file is byte-identical");
}

#[test]
fn only_the_missing_member_goes_and_every_comment_stays() {
    let present: Vec<&str> = CLAX_MEMBERS
        .iter()
        .copied()
        .filter(|m| *m != "crates/clax-worker/vfs")
        .collect();
    let d = tree_with(&present);
    let (toml, dropped) = cake_core::cargo::prune_members(CLAX_ROOT, d.path());
    assert_eq!(dropped, ["crates/clax-worker/vfs"]);
    assert_eq!(toml, CLAX_ROOT.replace("    \"crates/clax-worker/vfs\",\n", ""));
    assert!(toml.parse::<toml::Table>().is_ok(), "{toml}");
}

#[test]
fn a_member_with_a_trailing_comment_is_kept_when_present_and_dropped_by_name_when_not() {
    let src = "[workspace]\nmembers = [\n    \"crates/a\", # why a\n    \"crates/b\", # why b\n    \"crates/c\"\n]\n";
    let d = tree_with(&["crates/a", "crates/c"]);
    let (toml, dropped) = cake_core::cargo::prune_members(src, d.path());
    assert_eq!(dropped, ["crates/b"]);
    assert_eq!(
        toml,
        "[workspace]\nmembers = [\n    \"crates/a\", # why a\n    \"crates/c\"\n]\n"
    );
}

#[test]
fn blank_lines_and_glob_members_are_kept() {
    let src = "[workspace]\nmembers = [\n    \"crates/*\",\n\n    # note\n    \"crates/gone\",\n]\n";
    let d = tree_with(&["crates/a"]);
    let (toml, dropped) = cake_core::cargo::prune_members(src, d.path());
    assert_eq!(dropped, ["crates/gone"]);
    assert_eq!(
        toml,
        "[workspace]\nmembers = [\n    \"crates/*\",\n\n    # note\n]\n"
    );
}

/// main: a.rs (five lines) and README; wip: ONE commit that rewrites a.rs's fifth line and adds
/// notes.md and b.rs. The plan cuts it into a Rust slice, a docs slice and another Rust slice.
fn scoped_repo() -> (tempfile::TempDir, Cut, cake_core::lock::Lock) {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    out(p, &["init", "-q", "-b", "main"]);
    out(p, &["config", "user.email", "me@x"]);
    out(p, &["config", "user.name", "me"]);
    std::fs::write(p.join("README"), "r\n").unwrap();
    std::fs::write(p.join("a.rs"), "1\n2\n3\n4\n5\n").unwrap();
    out(p, &["add", "-A"]);
    out(p, &["commit", "-qm", "base"]);
    out(p, &["checkout", "-qb", "wip"]);
    std::fs::write(p.join("a.rs"), "1\n2\n3\n4\nfive\n").unwrap();
    std::fs::write(p.join("notes.md"), "n\n").unwrap();
    std::fs::write(p.join("b.rs"), "b\n").unwrap();
    out(p, &["add", "-A"]);
    out(p, &["commit", "-qm", "wip: everything"]);
    let plan = "[meta]\nbase = 'main'\n\
        [[slice]]\nid = '01-a'\ntake = ['a.rs']\n\
        [[slice]]\nid = '02-docs'\ntake = ['notes.md']\n\
        [[slice]]\nid = '03-b'\ntake = ['b.rs']\n\
        [fridge]\ntake = []\n";
    let cut = Cut::parse(plan).unwrap();
    let lock = ice(p, "main", "wip", plan, &cut).unwrap();
    (d, cut, lock)
}

fn scoped_bake(
    d: &tempfile::TempDir,
    cut: &Cut,
    lock: &cake_core::lock::Lock,
    gate: &str,
) -> anyhow::Result<Vec<cake_core::bake::Baked>> {
    bake(
        d.path(),
        "main",
        "wip",
        cut,
        lock,
        |id| id.to_string(),
        Some(gate),
        None,
    )
}

/// A `files` check gets only the slice's own changed files its glob matches; a docs-only slice runs
/// no Rust check at all.
#[test]
fn a_files_check_gets_only_the_slices_own_files_and_a_docs_slice_runs_no_rust_check() {
    let (d, cut, lock) = scoped_repo();
    let seen = d.path().join("seen");
    let gate = format!(
        "{{\"run\":\"echo {{files}} >> {}\",\"glob\":\"*.rs\",\"scope\":\"files\"}}",
        seen.display()
    );
    scoped_bake(&d, &cut, &lock, &gate).unwrap();
    assert_eq!(
        std::fs::read_to_string(&seen).unwrap(),
        "a.rs\nb.rs\n",
        "01-a gets a.rs, 03-b gets only b.rs (not 01-a's a.rs below it), 02-docs runs nothing"
    );
}

/// A `lines` check counts only the diagnostics on lines the slice adds: a warning on a line of
/// a.rs the slice leaves alone passes it, one on the line it rewrites fails it.
#[test]
fn a_lines_check_fails_a_slice_only_for_a_diagnostic_inside_its_hunks() {
    let (d, cut, lock) = scoped_repo();
    let diag = d.path().join("diag.json");
    let at = |line: usize| {
        std::fs::write(
            &diag,
            format!(
                "{{\"reason\":\"compiler-message\",\"message\":{{\"level\":\"warning\",\"message\":\"needless thing\",\"spans\":[{{\"file_name\":\"a.rs\",\"line_start\":{line},\"line_end\":{line},\"is_primary\":true}}]}}}}\n"
            ),
        )
        .unwrap();
        // the tool exits non-zero on any warning, as `clippy -D warnings` does
        let gate = format!(
            "{{\"run\":\"cat {} && exit 1\",\"glob\":\"*.rs\",\"scope\":\"lines\",\"format\":\"cargo-json\"}}",
            diag.display()
        );
        scoped_bake(&d, &cut, &lock, &gate)
    };
    assert!(at(2).is_ok(), "{:#}", at(2).unwrap_err());
    let e = format!("{:#}", at(5).unwrap_err());
    assert!(
        e.contains("01-a") && e.contains("a.rs:5: needless thing"),
        "{e}"
    );
    assert!(!e.contains("03-b"), "03-b does not add a.rs:5: {e}");
}

/// A check verifies and never writes: one that changes a file of the slice's tree fails, naming
/// the file, scoped or not.
#[test]
fn a_check_that_writes_to_the_slice_fails_naming_the_file() {
    let (d, cut, lock) = scoped_repo();
    for gate in [
        "{\"run\":\"for f in {files}; do echo x >> $f; done\",\"glob\":\"*.rs\",\"scope\":\"files\"}",
        "echo x >> a.rs",
    ] {
        let e = format!("{:#}", scoped_bake(&d, &cut, &lock, gate).unwrap_err());
        assert!(
            e.contains("never writes") && e.contains("a.rs"),
            "{gate}: {e}"
        );
    }
}
