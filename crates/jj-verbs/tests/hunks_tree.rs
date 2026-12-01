//! The hunk query over real trees (a git repo opened through jj-lib).
//!
//! The fixture is a stand-in for the cake-demo repo's `src/lib.rs` split (sponge -> frosting ->
//! slice + recipe): the real repo is not available here, so the file is rebuilt by hand with the
//! same shape (three `pub mod` lines far apart in one file, each in its own layer).

use std::path::Path;
use std::process::Command;

use cake_git::LibgitVcs;
use jj_verbs::Jj;
use jj_verbs::hunks::query::{Filesets, Picked, Query};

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

fn rev(d: &Path, r: &str) -> String {
    let o = Command::new("git")
        .arg("-C")
        .arg(d)
        .args(["rev-parse", r])
        .output()
        .unwrap();
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

const LIB_BASE: &str = "//! the cake demo\n\n// layer 1\n\nfn core() {}\n\n// layer 2\n\nfn more() {}\n\n// layer 3\n\nfn last() {}\n";
const LIB_WIP: &str = "//! the cake demo\n\n// layer 1\npub mod sponge;\n\nfn core() {}\n\n// layer 2\npub mod frosting;\n\nfn more() {}\n\n// layer 3\npub mod slice;\n\nfn last() {}\n";

struct Fixture {
    dir: tempfile::TempDir,
    base: String,
    wip: String,
}

fn fixture() -> Fixture {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    git(p, &["init", "-q", "-b", "main"]);
    git(p, &["config", "user.email", "t@t"]);
    git(p, &["config", "user.name", "t"]);
    std::fs::create_dir_all(p.join("src")).unwrap();
    std::fs::write(p.join("src/lib.rs"), LIB_BASE).unwrap();
    std::fs::write(p.join("old.txt"), "same content\n").unwrap();
    std::fs::write(p.join("run.sh"), "#!/bin/sh\necho hi\n").unwrap();
    std::fs::write(p.join("README.md"), "# demo\n\nold line\n").unwrap();
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "base"]);
    let base = rev(p, "HEAD");
    git(p, &["checkout", "-q", "-b", "wip"]);
    std::fs::write(p.join("src/lib.rs"), LIB_WIP).unwrap();
    std::fs::write(p.join("src/sponge.rs"), "pub fn sponge() {}\n").unwrap();
    std::fs::write(p.join("README.md"), "# demo\n\nnew line\n").unwrap();
    git(p, &["mv", "old.txt", "new.txt"]);
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(p.join("run.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::fs::write(p.join("blob.bin"), [0u8, 1, 2, 3, 0, 255]).unwrap();
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "wip"]);
    let wip = rev(p, "HEAD");
    Fixture { dir: d, base, wip }
}

fn changes(f: &Fixture) -> Vec<jj_verbs::hunks::query::FileChange> {
    Jj::open(&LibgitVcs::at(f.dir.path()))
        .unwrap()
        .file_changes(&f.base, &f.wip)
        .unwrap()
}

fn find<'a>(
    c: &'a [jj_verbs::hunks::query::FileChange],
    path: &str,
) -> &'a jj_verbs::hunks::query::FileChange {
    c.iter()
        .find(|f| f.path() == path)
        .unwrap_or_else(|| panic!("no {path}"))
}

#[test]
fn file_changes_tell_text_edits_adds_renames_modes_and_binaries_apart() {
    let f = fixture();
    let c = changes(&f);
    let lib = find(&c, "src/lib.rs");
    assert_eq!(
        lib.hunks.len(),
        3,
        "three pub mod lines far apart: {:?}",
        lib.hunks
    );
    assert!(lib.hunks.iter().all(|h| h.removed.is_empty()));
    let sponge = find(&c, "src/sponge.rs");
    assert_eq!(sponge.before_path, None);
    assert_eq!(sponge.hunks.len(), 1, "a new file is one insert hunk");
    let readme = find(&c, "README.md");
    assert_eq!(readme.hunks.len(), 1);
    let renamed = find(&c, "new.txt");
    assert_eq!(
        renamed.before_path.as_deref(),
        Some("old.txt"),
        "exact-content rename"
    );
    assert!(renamed.hunks.is_empty());
    assert!(
        c.iter().all(|f| f.path() != "old.txt"),
        "the delete half is folded into the rename"
    );
    let run = find(&c, "run.sh");
    assert!(run.mode_changed && run.hunks.is_empty());
    let blob = find(&c, "blob.bin");
    assert!(blob.binary_changed && blob.hunks.is_empty());
}

#[test]
fn the_lib_rs_split_picks_one_layers_hunk_at_a_time() {
    let f = fixture();
    let jj = Jj::open(&LibgitVcs::at(f.dir.path())).unwrap();
    let pick = |q: &str| -> Vec<(String, Vec<usize>)> {
        jj.select(&f.base, &f.wip, &Query::parse(q).unwrap())
            .unwrap()
            .into_iter()
            .filter(|(_, p)| !p.hunks.is_empty())
            .map(|(c, p)| (c.path().to_string(), p.hunks.into_iter().collect()))
            .collect()
    };
    assert_eq!(
        pick(r#"added(content:"pub mod sponge", path:src/lib.rs)"#),
        [("src/lib.rs".into(), vec![0])]
    );
    assert_eq!(
        pick(r#"added(content:"pub mod frosting")"#),
        [("src/lib.rs".into(), vec![1])]
    );
    assert_eq!(
        pick(r#"added(content:"pub mod slice")"#),
        [("src/lib.rs".into(), vec![2])]
    );
    assert_eq!(
        pick(r#"added(content:regex:"pub mod (sponge|slice)") & changed(path:src/lib.rs)"#),
        [("src/lib.rs".into(), vec![0, 2])]
    );
    // every hunk of the wip is in all(); the sum of the three layers + the rest is all of it
    let all: usize = pick("all()").iter().map(|(_, h)| h.len()).sum();
    let layers: usize = ["sponge", "frosting", "slice"]
        .iter()
        .map(|m| {
            pick(&format!(r#"added(content:"pub mod {m}")"#))
                .iter()
                .map(|(_, h)| h.len())
                .sum::<usize>()
        })
        .sum();
    let rest: usize = pick(r#"changed() ~ added(content:"pub mod ")"#)
        .iter()
        .map(|(_, h)| h.len())
        .sum();
    assert_eq!(layers + rest, all);
}

#[test]
fn file_level_predicates_and_filesets_work_on_real_trees() {
    let f = fixture();
    let jj = Jj::open(&LibgitVcs::at(f.dir.path())).unwrap();
    let files = |q: &str| -> Vec<String> {
        jj.select(&f.base, &f.wip, &Query::parse(q).unwrap())
            .unwrap()
            .into_iter()
            .filter(|(_, p)| p.file)
            .map(|(c, _)| c.path().to_string())
            .collect()
    };
    assert_eq!(files("renamed(from:old.txt, to:new.txt)"), ["new.txt"]);
    assert_eq!(files("mode_changed()"), ["run.sh"]);
    assert_eq!(
        files("binary_changed(path:'glob:\"**/*.bin\"')"),
        ["blob.bin"]
    );
    // the repo-aware matcher is the same language
    let m = jj.matcher("src").unwrap();
    assert!(m.matches(jj_lib::repo_path::RepoPath::from_internal_string("src/lib.rs").unwrap()));
    let _: &dyn Filesets = &jj;
    let _ = Picked::default();
}

fn picks(jj: &Jj, f: &Fixture, q: &str) -> Vec<(jj_verbs::hunks::query::FileChange, Picked)> {
    jj.select(&f.base, &f.wip, &Query::parse(q).unwrap())
        .unwrap()
        .into_iter()
        .filter(|(_, p)| !p.is_empty())
        .collect()
}

/// Union of picks per path (the cumulative selection after several steps).
fn union(
    a: Vec<(jj_verbs::hunks::query::FileChange, Picked)>,
    b: Vec<(jj_verbs::hunks::query::FileChange, Picked)>,
) -> Vec<(jj_verbs::hunks::query::FileChange, Picked)> {
    let mut out = a;
    for (f, p) in b {
        match out.iter_mut().find(|(g, _)| g.path() == f.path()) {
            Some((_, q)) => {
                q.file |= p.file;
                q.hunks.extend(p.hunks);
            }
            None => out.push((f, p)),
        }
    }
    out
}

#[test]
fn a_tree_with_one_hunk_applied_has_exactly_that_hunk() {
    let f = fixture();
    let jj = Jj::open(&LibgitVcs::at(f.dir.path())).unwrap();
    let t = jj
        .tree_with(
            &f.base,
            &f.wip,
            &picks(&jj, &f, r#"added(content:"pub mod frosting")"#),
        )
        .unwrap();
    let lib = jj.file_text(&t, "src/lib.rs").unwrap().unwrap();
    assert!(lib.contains("pub mod frosting;"));
    assert!(
        !lib.contains("pub mod sponge;") && !lib.contains("pub mod slice;"),
        "{lib}"
    );
    // nothing else of the wip came along
    assert!(jj.file_text(&t, "src/sponge.rs").unwrap().is_none());
    assert_eq!(
        jj.file_text(&t, "README.md").unwrap().unwrap(),
        "# demo\n\nold line\n"
    );
}

#[test]
fn the_layers_in_order_end_at_exactly_the_wip_tree() {
    // the cake invariant at hunk level: layers cumulatively applied rebuild wip, tree id for tree id
    let f = fixture();
    let jj = Jj::open(&LibgitVcs::at(f.dir.path())).unwrap();
    let steps = [
        r#"added(content:"pub mod sponge") | changed(path:src/sponge.rs)"#,
        r#"added(content:"pub mod frosting")"#,
        r#"added(content:"pub mod slice")"#,
        r#"all() ~ (added(content:"pub mod sponge") | added(content:"pub mod frosting") | added(content:"pub mod slice") | changed(path:src/sponge.rs))"#,
    ];
    let mut acc = Vec::new();
    let mut ids = Vec::new();
    for q in steps {
        acc = union(acc, picks(&jj, &f, q));
        let t = jj.tree_with(&f.base, &f.wip, &acc).unwrap();
        ids.push(jj.tree_id_hex(&t));
    }
    let wip = jj.tree_of(&f.wip).unwrap();
    assert_eq!(
        ids.last().unwrap(),
        &jj.tree_id_hex(&wip),
        "the last layer is wip"
    );
    let base = jj.tree_of(&f.base).unwrap();
    assert!(
        ids.iter().all(|i| *i != jj.tree_id_hex(&base)),
        "each step changed something"
    );
    let mut sorted = ids.clone();
    sorted.dedup();
    assert_eq!(sorted.len(), ids.len(), "every step is a different tree");
}

#[test]
fn file_level_picks_carry_renames_modes_and_binaries() {
    let f = fixture();
    let jj = Jj::open(&LibgitVcs::at(f.dir.path())).unwrap();
    let t = jj
        .tree_with(
            &f.base,
            &f.wip,
            &picks(&jj, &f, r#"renamed() | mode_changed() | binary_changed()"#),
        )
        .unwrap();
    assert!(
        jj.file_text(&t, "old.txt").unwrap().is_none(),
        "renamed away"
    );
    assert_eq!(
        jj.file_text(&t, "new.txt").unwrap().unwrap(),
        "same content\n"
    );
    assert!(jj.file_executable(&t, "run.sh").unwrap());
    assert!(
        jj.file_text(&t, "blob.bin").unwrap().is_none(),
        "binary is not text; presence is checked below"
    );
    assert!(jj.file_exists(&t, "blob.bin").unwrap());
}

#[test]
fn list_gives_serializable_hunk_infos_with_both_ids() {
    let f = fixture();
    let jj = Jj::open(&LibgitVcs::at(f.dir.path())).unwrap();
    let list = jj
        .list(
            &f.base,
            &f.wip,
            &Query::parse(r#"added(content:"pub mod ")"#).unwrap(),
        )
        .unwrap();
    assert_eq!(list.len(), 3, "the three pub mod lines in lib.rs");
    let v = serde_json::to_value(&list[0]).unwrap();
    assert_eq!(v["path"], "src/lib.rs");
    assert!(v["id"].as_str().unwrap().starts_with("hunk-"));
    assert!(v["lines_id"].as_str().unwrap().starts_with("hunk-"));
    assert_eq!(v["type"], "insert");
}
