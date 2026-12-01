//! Rewriting commits by hunk: split one commit in two, squash picked hunks into the parent.
//! Nothing here touches a ref: the new commits are written to the object store and returned by id.

use std::path::Path;
use std::process::Command;

use cake_git::LibgitVcs;
use jj_verbs::Jj;
use jj_verbs::hunks::query::Query;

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

const LIB_BASE: &str = "//! demo\n\n// layer 1\n\nfn core() {}\n\n// layer 2\n\nfn more() {}\n\n// layer 3\n\nfn last() {}\n";
const LIB_WIP: &str = "//! demo\n\n// layer 1\npub mod sponge;\n\nfn core() {}\n\n// layer 2\npub mod frosting;\n\nfn more() {}\n\n// layer 3\npub mod slice;\n\nfn last() {}\n";

/// base <- wip (one commit adding three `pub mod` lines and a new file)
fn fixture() -> (tempfile::TempDir, String, String) {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    git(p, &["init", "-q", "-b", "main"]);
    git(p, &["config", "user.email", "t@t"]);
    git(p, &["config", "user.name", "t"]);
    std::fs::create_dir_all(p.join("src")).unwrap();
    std::fs::write(p.join("src/lib.rs"), LIB_BASE).unwrap();
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "base"]);
    let base = rev(p, "HEAD");
    git(p, &["checkout", "-q", "-b", "wip"]);
    std::fs::write(p.join("src/lib.rs"), LIB_WIP).unwrap();
    std::fs::write(p.join("src/sponge.rs"), "pub fn sponge() {}\n").unwrap();
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "wip"]);
    let wip = rev(p, "HEAD");
    (d, base, wip)
}

fn q(s: &str) -> Query {
    Query::parse(s).unwrap()
}

#[test]
fn split_makes_a_first_commit_of_the_picked_hunks_and_leaves_the_rest_in_the_second() {
    let (d, base, wip) = fixture();
    let jj = Jj::open(&LibgitVcs::at(d.path())).unwrap();
    let r = jj
        .split(
            &wip,
            &q(r#"added(content:"pub mod sponge") | changed(path:src/sponge.rs)"#),
            "layer 1: sponge",
        )
        .unwrap();
    // the first commit sits on base and has only the sponge layer
    let first = jj.tree_of(&r.first).unwrap();
    let lib = jj.file_text(&first, "src/lib.rs").unwrap().unwrap();
    assert!(
        lib.contains("pub mod sponge;")
            && !lib.contains("pub mod frosting;")
            && !lib.contains("pub mod slice;")
    );
    assert!(jj.file_exists(&first, "src/sponge.rs").unwrap());
    assert_eq!(
        jj.parents_of(&r.first).unwrap(),
        std::slice::from_ref(&base)
    );
    assert_eq!(
        jj.description_of(&r.first).unwrap().trim(),
        "layer 1: sponge"
    );
    // the second commit sits on the first and is exactly the old wip tree
    assert_eq!(
        jj.parents_of(&r.second).unwrap(),
        std::slice::from_ref(&r.first)
    );
    let second = jj.tree_of(&r.second).unwrap();
    let old = jj.tree_of(&wip).unwrap();
    assert_eq!(
        jj.tree_id_hex(&second),
        jj.tree_id_hex(&old),
        "nothing lost, nothing doubled"
    );
    // no ref moved: the git branch still points at the old commit
    assert_eq!(rev(d.path(), "wip"), wip);
}

#[test]
fn split_refuses_a_query_that_picks_nothing_or_everything() {
    let (d, _, wip) = fixture();
    let jj = Jj::open(&LibgitVcs::at(d.path())).unwrap();
    let e = jj.split(&wip, &q("none()"), "x").unwrap_err().to_string();
    assert!(e.contains("nothing"), "{e}");
    let e = jj.split(&wip, &q("all()"), "x").unwrap_err().to_string();
    assert!(e.contains("everything"), "{e}");
}

#[test]
fn splitting_twice_walks_the_layers_up_and_the_last_commit_is_still_wip() {
    let (d, _, wip) = fixture();
    let jj = Jj::open(&LibgitVcs::at(d.path())).unwrap();
    let one = jj
        .split(
            &wip,
            &q(r#"added(content:"pub mod sponge") | changed(path:src/sponge.rs)"#),
            "sponge",
        )
        .unwrap();
    let two = jj
        .split(
            &one.second,
            &q(r#"added(content:"pub mod frosting")"#),
            "frosting",
        )
        .unwrap();
    assert_eq!(
        jj.parents_of(&two.first).unwrap(),
        std::slice::from_ref(&one.first)
    );
    assert_eq!(
        jj.parents_of(&two.second).unwrap(),
        std::slice::from_ref(&two.first)
    );
    let lib = jj
        .file_text(&jj.tree_of(&two.first).unwrap(), "src/lib.rs")
        .unwrap()
        .unwrap();
    assert!(
        lib.contains("pub mod sponge;")
            && lib.contains("pub mod frosting;")
            && !lib.contains("pub mod slice;")
    );
    let last = jj.tree_of(&two.second).unwrap();
    assert_eq!(
        jj.tree_id_hex(&last),
        jj.tree_id_hex(&jj.tree_of(&wip).unwrap())
    );
}

#[test]
fn squash_into_the_parent_moves_the_picked_hunks_down_and_keeps_the_childs_tree() {
    let (d, _, wip) = fixture();
    let jj = Jj::open(&LibgitVcs::at(d.path())).unwrap();
    let s = jj
        .split(
            &wip,
            &q(r#"added(content:"pub mod sponge") | changed(path:src/sponge.rs)"#),
            "sponge",
        )
        .unwrap();
    // push the frosting hunk of the second commit down into the first
    let r = jj
        .squash_into(
            &s.second,
            &s.first,
            &q(r#"added(content:"pub mod frosting")"#),
        )
        .unwrap();
    let into = jj.tree_of(&r.into).unwrap();
    let lib = jj.file_text(&into, "src/lib.rs").unwrap().unwrap();
    assert!(
        lib.contains("pub mod sponge;")
            && lib.contains("pub mod frosting;")
            && !lib.contains("pub mod slice;"),
        "{lib}"
    );
    // the child kept its tree (= wip) and now sits on the rewritten parent
    let from = jj.tree_of(&r.from).unwrap();
    assert_eq!(
        jj.tree_id_hex(&from),
        jj.tree_id_hex(&jj.tree_of(&wip).unwrap())
    );
    assert_eq!(
        jj.parents_of(&r.from).unwrap(),
        std::slice::from_ref(&r.into)
    );
}

#[test]
fn squash_into_something_that_is_not_the_parent_is_refused() {
    let (d, base, wip) = fixture();
    let jj = Jj::open(&LibgitVcs::at(d.path())).unwrap();
    let s = jj
        .split(
            &wip,
            &q(r#"added(content:"pub mod sponge") | changed(path:src/sponge.rs)"#),
            "sponge",
        )
        .unwrap();
    // base is the parent's parent, not the parent
    let e = jj
        .squash_into(&s.second, &base, &q("all()"))
        .unwrap_err()
        .to_string();
    assert!(e.contains("parent"), "{e}");
}
