//! `cake pr-slice`: a pull request is exactly one planned slice, with its intent recorded.

use std::path::Path;
use std::process::Command;

fn git(d: &Path, a: &[&str]) -> String {
    let o = Command::new("git").arg("-C").arg(d).args(a).output().unwrap();
    assert!(o.status.success(), "{a:?}: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8(o.stdout).unwrap().trim().to_string()
}

struct World {
    d: tempfile::TempDir,
    wip: String,
}

fn record(id: &str, file: &str, slice: &str) -> String {
    format!(
        r#"{{"metabox":"1","type":"annotation","subject":"{file}","issuer":"seat:t","created_at":"2026-12-02T00:00:00Z","id":"{id}","body":{{"kind":"intent","summary":"why {slice}","tags":["slice:{slice}"]}}}}"#
    )
}

fn both() -> String {
    format!("{}\n{}\n", record("i1", "src/a.rs", "one"), record("i2", "src/b.rs", "two"))
}

/// A wip of two slices; `a` is what slice one adds to src/a.rs, `b` what slice two adds to src/b.rs.
fn world(a: &str, b: &str, qual: &str) -> World {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    git(p, &["init", "-q", "-b", "main"]);
    git(p, &["config", "user.email", "t@t"]);
    git(p, &["config", "user.name", "t"]);
    std::fs::create_dir_all(p.join("src")).unwrap();
    std::fs::write(p.join("src/a.rs"), "// a\n").unwrap();
    std::fs::write(p.join("src/b.rs"), "// b\n").unwrap();
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "base"]);
    git(p, &["checkout", "-qb", "wip"]);
    std::fs::write(p.join("src/a.rs"), format!("// a\n{a}")).unwrap();
    std::fs::write(p.join("src/b.rs"), format!("// b\n{b}")).unwrap();
    std::fs::write(p.join(".qual"), qual).unwrap();
    std::fs::create_dir_all(p.join("cake/live")).unwrap();
    std::fs::write(
        p.join("cake/live/pr.toml"),
        "[meta]\nbase='main'\n[[slice]]\nid='one'\ntitle='one'\nbase='main'\ntake=['src/a.rs']\n[[slice]]\nid='two'\ntitle='two'\nbase='main'\ntake=['src/b.rs']\n[fridge]\ntake=[]\nnever=['.qual','cake/live/**']\n",
    )
    .unwrap();
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "wip"]);
    let wip = git(p, &["rev-parse", "HEAD"]);
    World { d, wip }
}

/// A pull request branch off main: src/a.rs as `a`, the other `files`, on a commit that says `message`.
fn pull(w: &World, a: &str, files: &[(&str, &str)], message: &str) -> String {
    let p = w.d.path();
    git(p, &["checkout", "-q", "-B", "pull", "main"]);
    for (f, text) in [("src/a.rs", a)].iter().chain(files) {
        std::fs::create_dir_all(p.join(f).parent().unwrap()).unwrap();
        std::fs::write(p.join(f), text).unwrap();
    }
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", message]);
    git(p, &["rev-parse", "HEAD"])
}

const ONE: &str = "one\n\nCake-Slice: one\n";

fn check(w: &World, head: &str) -> (bool, String) {
    let o = Command::new(env!("CARGO_BIN_EXE_cake"))
        .current_dir(w.d.path())
        .args(["pr-slice", "--wip", &w.wip, "--pr-base", "main", "--head", head])
        .output()
        .unwrap();
    let out = [o.stdout, o.stderr].map(|b| String::from_utf8(b).unwrap()).join("");
    (o.status.success(), out)
}

fn refused(w: &World, head: &str, why: &str) {
    let (ok, out) = check(w, head);
    assert!(!ok && out.contains(why), "{why}: {out}");
}

#[test]
fn a_pull_request_that_is_one_planned_slice_passes() {
    let w = world("pub fn one() {}\n", "pub fn two() {}\n", &both());
    let head = pull(&w, "// a\npub fn one() {}\n", &[], ONE);
    let (ok, out) = check(&w, &head);
    assert!(ok && out.contains("one: is exactly its slice"), "{out}");
    // and still does when main has moved on under it
    let p = w.d.path();
    git(p, &["checkout", "-q", "main"]);
    std::fs::write(p.join("other.txt"), "o\n").unwrap();
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "main moves"]);
    let (ok, out) = check(&w, &head);
    assert!(ok, "{out}");
}

#[test]
fn an_extra_hunk_is_refused() {
    let w = world("pub fn one() {}\n", "pub fn two() {}\n", &both());
    let head = pull(&w, "// a\npub fn one() {}\n", &[("src/b.rs", "// b\npub fn two() {}\n")], ONE);
    refused(&w, &head, "extra hunk: src/b.rs#");
}

#[test]
fn a_missing_hunk_is_refused() {
    let w = world("pub fn one() {}\n", "pub fn two() {}\n", &both());
    let head = pull(&w, "// a\npub fn other() {}\n", &[], ONE);
    refused(&w, &head, "missing hunk: src/a.rs#");
    // a changed hunk is also an extra one
    refused(&w, &head, "extra hunk: src/a.rs#");
}

#[test]
fn a_slice_that_needs_a_later_slice_is_refused() {
    let w = world("pub fn one() { later_helper() }\n", "pub fn later_helper() {}\n", &both());
    let head = pull(&w, "// a\npub fn one() { later_helper() }\n", &[], ONE);
    refused(&w, &head, "needs a later slice: one: ");
}

#[test]
fn a_slice_with_no_intent_record_is_refused() {
    let w = world("pub fn one() {}\n", "pub fn two() {}\n", &record("i2", "src/b.rs", "two"));
    let head = pull(&w, "// a\npub fn one() {}\n", &[], ONE);
    refused(&w, &head, "no record: ");
}

#[test]
fn a_record_of_another_slice_or_about_another_file_is_refused() {
    // the only record on the slice's file names another slice
    let w = world("pub fn one() {}\n", "pub fn two() {}\n", &record("i1", "src/a.rs", "two"));
    let head = pull(&w, "// a\npub fn one() {}\n", &[], ONE);
    refused(&w, &head, "no record: ");
    // a record names this slice and is about a file it does not change
    let qual = format!("{}{}\n", both(), record("i3", "src/b.rs", "one"));
    let w = world("pub fn one() {}\n", "pub fn two() {}\n", &qual);
    let head = pull(&w, "// a\npub fn one() {}\n", &[], ONE);
    refused(&w, &head, "wrong record: ");
}

#[test]
fn a_pull_request_cake_did_not_cut_is_refused() {
    let w = world("pub fn one() {}\n", "pub fn two() {}\n", &both());
    let head = pull(&w, "// a\npub fn one() {}\n", &[], "one");
    refused(&w, &head, "not a slice: its head commit has no Cake-Slice trailer");
    let head = pull(&w, "// a\npub fn one() {}\n", &[], "one\n\nCake-Slice: three\n");
    refused(&w, &head, "not a slice: the plan has no slice `three`");
}

#[test]
fn the_pull_requests_own_plan_and_records_are_not_read() {
    let w = world("pub fn one() {}\n", "pub fn two() {}\n", &both());
    let own = "[meta]\nbase='main'\n[[slice]]\nid='one'\ntitle='one'\ntake=['**']\n[fridge]\ntake=[]\n";
    let head = pull(&w, "// a\npub fn one() {}\npub fn more() {}\n", &[("cake/live/pr.toml", own), (".qual", &both())], ONE);
    refused(&w, &head, "extra hunk: src/a.rs#");
    refused(&w, &head, "extra hunk: cake/live/pr.toml#");
    // a wip that is a branch name is not pinned
    let o = Command::new(env!("CARGO_BIN_EXE_cake"))
        .current_dir(w.d.path())
        .args(["pr-slice", "--wip", "wip", "--pr-base", "main", "--head", &head])
        .output()
        .unwrap();
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("--wip is a full commit id"));
}
