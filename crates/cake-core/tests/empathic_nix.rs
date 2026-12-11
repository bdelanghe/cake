//! On an Empathic plan (`[meta] repo = "empathic/..."`) Nix stays in the fridge: any `*.nix`,
//! any `flake.lock` and the top-level `nix/` are never served, without the plan listing them.

use std::path::Path;
use std::process::Command;

use cake_core::cut::{Cut, EMPATHIC_NIX_WHY};
use cake_core::diff::Unit;
use cake_core::lock::ice;
use cake_core::plan::{draft, draft_in, show};
use cake_core::records::{parse_record, plan};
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

/// main: README; wip: Rust, notes and Nix (a flake, its lock, `nix/`, a nested `default.nix`).
fn repo() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    git(p, &["init", "-q", "-b", "main"]);
    git(p, &["config", "user.email", "me@x"]);
    git(p, &["config", "user.name", "me"]);
    std::fs::write(p.join("README"), "r\n").unwrap();
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "base"]);
    git(p, &["checkout", "-qb", "wip"]);
    std::fs::create_dir_all(p.join("src/a")).unwrap();
    std::fs::create_dir_all(p.join("nix")).unwrap();
    for (f, t) in [
        ("src/lib.rs", "pub fn served() {}\n"),
        ("src/a/default.nix", "{ }\n"),
        ("notes.md", "n\n"),
        ("flake.nix", "{ }\n"),
        ("flake.lock", "{}\n"),
        ("nix/x.toml", "pinned = true\n"),
    ] {
        std::fs::write(p.join(f), t).unwrap();
    }
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "wip: everything"]);
    d
}

/// One slice that takes `flake.nix` by name and `src/**` (so `src/a/default.nix` too, as a glob);
/// the fridge the rest of the Nix. `meta` is the plan's `[meta]` lines.
fn plan_text(meta: &str) -> String {
    format!(
        "[meta]\n{meta}\n[[slice]]\nid = \"pr/1\"\ntitle = \"all\"\ntake = [\"src/**\", \"notes.md\", \"flake.nix\"]\n\n[fridge]\ntake = [\"flake.lock\", \"nix/**\"]\n"
    )
}

#[test]
fn an_empathic_slice_that_names_nix_is_not_iced_and_says_why() {
    let d = repo();
    let p = d.path();
    let text = plan_text("repo = \"empathic/clax\"");
    let e = ice(p, "main", "wip", &text, &Cut::parse(&text).unwrap()).unwrap_err();
    assert!(
        e.iter().any(|x| x.contains("pr/1")
            && x.contains("flake.nix")
            && x.contains(EMPATHIC_NIX_WHY)),
        "{e:?}"
    );
    // `src/**` reaches `src/a/default.nix` only as a glob: the fridge's, quietly
    assert!(!e.iter().any(|x| x.contains("default.nix")), "{e:?}");
    // the plan's own never is untouched: the class is added, never written into the plan
    assert!(Cut::parse(&text).unwrap().fridge.never.is_empty());
}

/// A slice whose glob reaches Nix only as a glob (`**`, `src/**`) is iced: the Nix goes to the
/// fridge, the rest is served, and nothing names the Nix. The plan's own `never` stays strict.
#[test]
fn an_empathic_slice_that_reaches_nix_only_by_a_glob_is_iced_with_the_nix_in_the_fridge() {
    let d = repo();
    let p = d.path();
    let us = units(p, "main", "wip").unwrap();
    let text = "[meta]\nrepo = \"empathic/clax\"\n\n[[slice]]\nid = \"pr/1\"\ntitle = \"all\"\ntake = [\"**\"]\n\n[fridge]\ntake = []\n";
    let cut = Cut::parse(text).unwrap();
    let r = ice(p, "main", "wip", text, &cut);
    assert!(r.is_ok(), "{r:?}");
    let owners = show(&us, &cut).unwrap();
    let held = |o: &str| -> Vec<String> {
        let mut v: Vec<String> = owners
            .iter()
            .filter(|x| x.owner == o)
            .flat_map(|x| x.hunks.iter().map(|h| h.path.clone()))
            .collect();
        v.sort();
        v
    };
    assert_eq!(
        held("fridge"),
        ["flake.lock", "flake.nix", "nix/x.toml", "src/a/default.nix"]
    );
    assert_eq!(held("pr/1"), ["notes.md", "src/lib.rs"]);
    // the same glob over the plan's own never is still a problem
    let own = text.replace("take = []\n", "take = []\nnever = [\"notes.md\"]\n");
    let e = ice(p, "main", "wip", &own, &Cut::parse(&own).unwrap()).unwrap_err();
    assert!(e.iter().any(|x| x.contains("pr/1") && x.contains("notes.md")), "{e:?}");
}

/// A rename out of the Nix class deletes a Nix file upstream: on an Empathic plan it is the
/// fridge's, so a slice that names its new path is not iced, and one whose glob reaches it leaves
/// it to the fridge.
#[test]
fn an_empathic_rename_out_of_nix_stays_in_the_fridge() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    git(p, &["init", "-q", "-b", "main"]);
    git(p, &["config", "user.email", "me@x"]);
    git(p, &["config", "user.name", "me"]);
    std::fs::create_dir_all(p.join("nix")).unwrap();
    std::fs::write(p.join("nix/overlay.toml"), "a = 1\nb = 2\nc = 3\n").unwrap();
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "base"]);
    git(p, &["checkout", "-qb", "wip"]);
    std::fs::create_dir_all(p.join("tools")).unwrap();
    git(p, &["mv", "nix/overlay.toml", "tools/overlay.toml"]);
    std::fs::write(p.join("tools/run.sh"), "echo\n").unwrap();
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "wip: move the overlay"]);
    let us = units(p, "main", "wip").unwrap();
    assert!(
        us.iter().any(|u| u.path == "tools/overlay.toml" && u.header.contains("rename from")),
        "git saw a rename: {us:?}"
    );
    let plan = |meta: &str, take: &str| {
        format!(
            "[meta]\n{meta}\n\n[[slice]]\nid = \"pr/1\"\ntitle = \"tools\"\ntake = [{take}]\n\n[fridge]\ntake = []\n"
        )
    };
    let named = plan(
        "repo = \"empathic/clax\"",
        "\"tools/overlay.toml\", \"tools/run.sh\"",
    );
    let e = ice(p, "main", "wip", &named, &Cut::parse(&named).unwrap()).unwrap_err();
    assert!(
        e.iter().any(|x| x.contains("pr/1")
            && x.contains("tools/overlay.toml")
            && x.contains(EMPATHIC_NIX_WHY)),
        "{e:?}"
    );
    let glob = plan("repo = \"empathic/clax\"", "\"tools/**\"");
    let cut = Cut::parse(&glob).unwrap();
    assert!(ice(p, "main", "wip", &glob, &cut).is_ok(), "{glob}");
    let owners = show(&us, &cut).unwrap();
    let fridge: Vec<&str> = owners
        .iter()
        .filter(|x| x.owner == "fridge")
        .flat_map(|x| x.hunks.iter().map(|h| h.path.as_str()))
        .collect();
    assert_eq!(fridge, ["tools/overlay.toml"]);
    // another repository's plan serves the rename as it always did
    let other = plan(
        "repo = \"bdelanghe/cake\"",
        "\"tools/overlay.toml\", \"tools/run.sh\"",
    );
    let r = ice(p, "main", "wip", &other, &Cut::parse(&other).unwrap());
    assert!(r.is_ok(), "{r:?}");
}

#[test]
fn the_same_plan_for_another_repository_or_none_is_iced() {
    let d = repo();
    let p = d.path();
    for meta in ["repo = \"bdelanghe/cake\"", ""] {
        let text = plan_text(meta);
        let r = ice(p, "main", "wip", &text, &Cut::parse(&text).unwrap());
        assert!(r.is_ok(), "{meta:?}: {r:?}");
    }
}

#[test]
fn an_empathic_draft_puts_the_nix_in_the_fridge_and_is_iced() {
    let d = repo();
    let p = d.path();
    let us = units(p, "main", "wip").unwrap();
    let text = draft_in(&us, "main", Some("empathic/clax"));
    assert!(text.contains("repo = \"empathic/clax\"\n"), "{text}");
    // no slice names a Nix path; `src` keeps its glob, so a file added there later is still taken
    for nix in ["flake.nix", "flake.lock", "nix/", "default.nix"] {
        assert!(!text.contains(nix), "{nix}: {text}");
    }
    assert!(text.contains("take = [\"src/**\"]"), "{text}");
    let cut = Cut::parse(&text).unwrap();
    assert!(cut.empathic());
    assert!(ice(p, "main", "wip", &text, &cut).is_ok(), "{text}");
    let owners = show(&us, &cut).unwrap();
    let held = |o: &str| -> Vec<String> {
        let mut v: Vec<String> = owners
            .iter()
            .filter(|x| x.owner == o)
            .flat_map(|x| x.hunks.iter().map(|h| h.path.clone()))
            .collect();
        v.sort();
        v
    };
    assert_eq!(
        held("fridge"),
        ["flake.lock", "flake.nix", "nix/x.toml", "src/a/default.nix"]
    );
    // the rest is served; `src/**` reaches `src/a/default.nix` only as a glob, so the fridge has it
    assert_eq!(held("pr/src"), ["src/lib.rs"]);
    assert_eq!(held("pr/root"), ["notes.md"]);
    assert!(!cut.slices.iter().any(|s| s.id == "pr/nix"), "{text}");

    // another repository's draft is the draft it always was, with its repository named
    assert_eq!(
        draft_in(&us, "main", Some("bdelanghe/cake")),
        format!("[meta]\nrepo = \"bdelanghe/cake\"\n\n{}", draft(&us))
    );
    assert_eq!(draft_in(&us, "main", None), draft(&us));
}

#[test]
fn an_empathic_plan_from_pr_records_narrows_the_nix_out_without_listing_it() {
    let unit = |path: &str| Unit {
        path: path.into(),
        id: "000000000000".into(),
        header: String::new(),
        body: String::new(),
        whole_file: true,
    };
    let units = [unit("src/lib.rs"), unit("src/a/default.nix"), unit("flake.nix")];
    let r = parse_record(
        "01-a",
        "# a\n\nStatus: draft · Base: main\n\nPaths (x):\n```\nsrc\nflake.nix\n```\n",
    );
    let (text, _) = plan(&[r], &[], &units, "main", true, &[], Some("empathic/clax"));
    let cut = Cut::parse(&text).unwrap();
    assert_eq!(cut.meta.repo.as_deref(), Some("empathic/clax"));
    // the record's exact `flake.nix` is dropped; its `src/**` is kept, reaching the Nix as a glob
    assert_eq!(cut.slices[0].take, ["src/**"], "{text}");
    assert!(cut.fridge.never.is_empty(), "{text}");
    let owned = resolve(&units, &cut).expect("iced as drafted");
    assert_eq!(owned["fridge"], [1, 2]);
}
