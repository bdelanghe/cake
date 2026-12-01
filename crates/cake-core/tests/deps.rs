//! `cake deps`: a slice that needs what only a later owner has.

use std::path::Path;
use std::process::Command;

use cake_git::LibgitVcs;
use cake_core::cut::Cut;
use cake_core::lock::{dependencies, ice};
use cake_core::resolve::resolve;
use cake_core::tree::units;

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

/// base: a crate with `struct Turn { pub text: String }` and one literal of it, and `fn old()`
/// (so `old` is known to the base); wip: the edits in `files`.
fn repo(files: &[(&str, &str)]) -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    git(p, &["init", "-q", "-b", "main"]);
    git(p, &["config", "user.email", "t@t"]);
    git(p, &["config", "user.name", "t"]);
    std::fs::create_dir_all(p.join("c/src")).unwrap();
    std::fs::create_dir_all(p.join("other/src")).unwrap();
    std::fs::write(
        p.join("c/src/lib.rs"),
        "pub struct Turn {\n    pub text: String,\n}\n\npub fn old() {}\n",
    )
    .unwrap();
    std::fs::write(
        p.join("c/src/make.rs"),
        "use crate::Turn;\n\npub fn make() -> Turn {\n    Turn {\n        text: String::new(),\n    }\n}\n",
    )
    .unwrap();
    std::fs::write(p.join("other/src/lib.rs"), "pub fn x() {}\n").unwrap();
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "base"]);
    git(p, &["checkout", "-qb", "wip"]);
    for (f, t) in files {
        std::fs::create_dir_all(p.join(f).parent().unwrap()).unwrap();
        std::fs::write(p.join(f), t).unwrap();
    }
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "wip"]);
    d
}

fn deps_of(p: &Path, plan: &str) -> Vec<String> {
    let cut = Cut::parse(plan).unwrap();
    let us = units(&LibgitVcs::at(p), "main", "wip").unwrap();
    let owned = resolve(&us, &cut).unwrap();
    dependencies(&LibgitVcs::at(p), "main", "wip", &cut, &us, &owned)
        .unwrap()
        .iter()
        .map(|d| d.to_string())
        .collect()
}

#[test]
fn a_field_added_before_its_initializers_is_a_dependency_with_its_move() {
    let d = repo(&[
        (
            "c/src/lib.rs",
            "pub struct Turn {\n    pub text: String,\n    pub provider: Option<String>,\n}\n\npub fn old() {}\n",
        ),
        (
            "c/src/make.rs",
            "use crate::Turn;\n\npub fn make() -> Turn {\n    Turn {\n        text: String::new(),\n        provider: None,\n    }\n}\n",
        ),
    ]);
    let plan = "[meta]\nbase='main'\n[[slice]]\nid='s1'\ntitle='field'\ntake=['c/src/lib.rs']\n[[slice]]\nid='s2'\ntitle='init'\ntake=['c/src/make.rs']\n[fridge]\ntake=[]\n";
    let ds = deps_of(d.path(), plan);
    assert_eq!(ds.len(), 1, "{ds:?}");
    assert!(ds[0].starts_with("s1: c/src/lib.rs#"), "{}", ds[0]);
    assert!(ds[0].contains("adds field `Turn.provider`"));
    assert!(
        ds[0].contains("fix: cake move c/src/make.rs#") && ds[0].ends_with(" s1"),
        "{}",
        ds[0]
    );
    // ice refuses it, and the named move fixes it
    assert!(ice(&LibgitVcs::at(d.path()), "main", "wip", plan, &Cut::parse(plan).unwrap()).is_err());
    let together = "[meta]\nbase='main'\n[[slice]]\nid='s1'\ntitle='field'\ntake=['c/src/lib.rs','c/src/make.rs']\n[fridge]\ntake=[]\n";
    assert!(deps_of(d.path(), together).is_empty());
    assert!(
        ice(
            &LibgitVcs::at(d.path()),
            "main",
            "wip",
            together,
            &Cut::parse(together).unwrap()
        )
        .is_ok()
    );
}

#[test]
fn a_new_name_used_before_the_slice_that_defines_it_is_a_dependency() {
    let d = repo(&[
        (
            "c/src/lib.rs",
            "pub struct Turn {\n    pub text: String,\n}\n\npub fn old() {}\n\npub fn fresh_helper() {}\n",
        ),
        (
            "c/src/use.rs",
            "pub fn caller() {\n    crate::fresh_helper();\n    crate::old();\n}\n",
        ),
    ]);
    let plan = "[meta]\nbase='main'\n[[slice]]\nid='s1'\ntitle='user'\ntake=['c/src/use.rs']\n[[slice]]\nid='s2'\ntitle='def'\ntake=['c/src/lib.rs']\n[fridge]\ntake=[]\n";
    let ds = deps_of(d.path(), plan);
    assert_eq!(ds.len(), 1, "{ds:?}");
    assert!(
        ds[0].contains("uses `fresh_helper`, defined later in s2"),
        "{}",
        ds[0]
    );
    assert!(ds[0].contains("fix: cake move c/src/lib.rs#"));
    // the other order is fine: definition first
    let ok = "[meta]\nbase='main'\n[[slice]]\nid='s1'\ntitle='def'\ntake=['c/src/lib.rs']\n[[slice]]\nid='s2'\ntitle='user'\ntake=['c/src/use.rs']\n[fridge]\ntake=[]\n";
    assert!(deps_of(d.path(), ok).is_empty());
}

#[test]
fn known_names_other_crates_tests_and_new_literals_are_not_dependencies() {
    let d = repo(&[
        // a later slice defines `x2` in ANOTHER crate and `old2` in a test: neither reachable by name
        ("other/src/lib.rs", "pub fn x() {}\npub fn x2() {}\n"),
        ("c/tests/t.rs", "fn old2() {}\n"),
        // a later slice adds a whole new literal with the new field: it carries its own field
        (
            "c/src/lib.rs",
            "pub struct Turn {\n    pub text: String,\n    pub provider: Option<String>,\n}\n\npub fn old() {}\n",
        ),
        (
            "c/src/more.rs",
            "use crate::Turn;\n\npub fn more() -> Turn {\n    Turn {\n        text: String::new(),\n        provider: None,\n    }\n}\n",
        ),
        (
            "c/src/use.rs",
            "pub fn caller() {\n    x2();\n    old2();\n    old();\n}\n",
        ),
    ]);
    let plan = "[meta]\nbase='main'\n[[slice]]\nid='s1'\ntitle='uses'\ntake=['c/src/use.rs','c/src/lib.rs']\n[[slice]]\nid='s2'\ntitle='later'\ntake=['other/src/lib.rs','c/tests/t.rs','c/src/more.rs']\n[fridge]\ntake=[]\n";
    assert!(
        deps_of(d.path(), plan).is_empty(),
        "{:?}",
        deps_of(d.path(), plan)
    );
}

#[test]
fn a_slice_on_the_trunk_needs_what_another_chain_defines_and_plan_chains_it() {
    // the wip: c/src/lib.rs gains `pub fn fresh()`, and c/src/make.rs (a separate slice) calls it
    let d = repo(&[
        (
            "c/src/lib.rs",
            "pub struct Turn {\n    pub text: String,\n}\n\npub fn old() {}\n\npub fn fresh() {}\n",
        ),
        (
            "c/src/make.rs",
            "use crate::Turn;\n\npub fn make() -> Turn {\n    crate::fresh();\n    Turn {\n        text: String::new(),\n    }\n}\n",
        ),
    ]);
    let p = d.path();
    // both on the trunk: lib comes first in the plan, but make does not stand on it, so make's
    // tree lacks `fresh`: a dependency (as one chain, lib first, there is none)
    let two = |make_base: &str| {
        format!(
            "[[slice]]\nid='lib'\ntitle='lib'\nbase='main'\ntake=['c/src/lib.rs']\n[[slice]]\nid='make'\ntitle='make'\nbase='{make_base}'\ntake=['c/src/make.rs']\n[fridge]\ntake=[]\n"
        )
    };
    let ds = deps_of(p, &two("main"));
    assert_eq!(ds.len(), 1, "{ds:?}");
    assert!(ds[0].starts_with("make: c/src/make.rs#"), "{ds:?}");
    assert!(deps_of(p, &two("lib")).is_empty());
    // what `cake plan` does with it: make stands on lib (lib moved first when it came later)
    let later = "[[slice]]\nid='make'\ntitle='make'\nbase='main'\ntake=['c/src/make.rs']\n[[slice]]\nid='lib'\ntitle='lib'\nbase='main'\ntake=['c/src/lib.rs']\n[fridge]\ntake=[]\n";
    let cut = Cut::parse(later).unwrap();
    let us = units(&LibgitVcs::at(p), "main", "wip").unwrap();
    let owned = resolve(&us, &cut).unwrap();
    let found = dependencies(&LibgitVcs::at(p), "main", "wip", &cut, &us, &owned).unwrap();
    let (plan, made) = cake_core::plan::chain_by_deps(later, &found).unwrap();
    assert_eq!(made, [("make".to_string(), "lib".to_string())]);
    let c = Cut::parse(&plan).unwrap();
    let ids: Vec<&str> = c.slices.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, ["lib", "make"]);
    assert_eq!(c.slices[1].base.as_deref(), Some("lib"));
    assert!(deps_of(p, &plan).is_empty());
}
