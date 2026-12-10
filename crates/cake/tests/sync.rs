//! `cake sync`: after a landing, the slices main has (by content, not order) are marked landed;
//! the plan shrinks only once the wip is rebased onto main, and keeps every open PR's branch.

use std::path::Path;
use std::process::{Command, Output};

fn git(d: &Path, a: &[&str]) -> String {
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
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

fn write(d: &Path, f: &str, text: &str) {
    std::fs::write(d.join(f), text).unwrap();
}

fn cake(d: &Path, a: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_cake"))
        .current_dir(d)
        // never the host's state folder: a served slice asks for fresh shop snapshots there
        .env("XDG_STATE_HOME", concat!(env!("CARGO_TARGET_TMPDIR"), "/xdg-state"))
        .args(a)
        .args(["--wip", "wip", "--plan", "plan.toml"])
        .output()
        .unwrap()
}

fn ok(o: Output) -> String {
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).into_owned()
}

const PLAN: &str = "[meta]
base = 'main'
branch = 'stack/{n}-{id}'

[[slice]]
id = 'one'
title = 'one'
take = ['a.txt']

[[slice]]
id = 'two'
title = 'two'
take = ['b.txt']

[[slice]]
id = 'three'
title = 'three'
take = ['c.txt']

[fridge]
take = []
";

#[test]
fn landed_slices_are_marked_by_content_and_the_plan_shrinks_after_the_wip_is_rebased() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    git(p, &["init", "-q", "-b", "main"]);
    git(p, &["config", "user.email", "t@t"]);
    git(p, &["config", "user.name", "t"]);
    for f in ["a.txt", "b.txt", "c.txt", "d.txt"] {
        write(p, f, &format!("{f} at the base\n"));
    }
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "base"]);
    git(p, &["checkout", "-q", "-b", "wip"]);
    for f in ["a.txt", "b.txt", "c.txt"] {
        write(p, f, &format!("{f} on the wip\n"));
    }
    git(p, &["commit", "-qam", "wip"]);
    write(p, "plan.toml", PLAN);
    ok(cake(p, &["ice"]));
    ok(cake(p, &["pin", "one"]));

    // nothing landed yet
    let out = ok(cake(p, &["sync"]));
    assert!(out.contains("nothing has landed on main"), "{out}");

    // one and three land (out of order), and main moves on its own (d.txt)
    git(p, &["checkout", "-q", "main"]);
    write(p, "a.txt", "a.txt on the wip\n");
    write(p, "c.txt", "c.txt on the wip\n");
    write(p, "d.txt", "d.txt moved on main\n");
    git(p, &["commit", "-qam", "land one and three"]);

    // the wip is not rebased yet: marked, the plan waits, nothing is written even with --apply
    let out = ok(cake(p, &["sync", "--apply"]));
    assert!(out.contains("landed one: main has its content"), "{out}");
    assert!(out.contains("open   two: main differs at b.txt"), "{out}");
    assert!(out.contains("landed three: main has its content"), "{out}");
    assert!(out.contains("the plan waits"), "{out}");
    assert_eq!(std::fs::read_to_string(p.join("plan.toml")).unwrap(), PLAN);

    // the author rebases the wip (cake never does): what is left is b.txt
    let wip = git(p, &["rev-parse", "wip"]);
    git(p, &["checkout", "-q", "-B", "wip", "main"]);
    write(p, "b.txt", "b.txt on the wip\n");
    git(p, &["commit", "-qam", "wip, rebased"]);
    assert_ne!(git(p, &["rev-parse", "wip"]), wip);

    // a dry run first: says what --apply drops, writes nothing
    let out = ok(cake(p, &["sync"]));
    assert!(
        out.contains("dry run: --apply drops one, three and re-bases the plan on main"),
        "{out}"
    );
    assert_eq!(std::fs::read_to_string(p.join("plan.toml")).unwrap(), PLAN);

    let out = ok(cake(p, &["sync", "--apply"]));
    assert!(out.contains("dropped one, three"), "{out}");
    let plan = std::fs::read_to_string(p.join("plan.toml")).unwrap();
    let t: toml::Table = toml::from_str(&plan).unwrap();
    let slices = t["slice"].as_array().unwrap();
    assert_eq!(slices.len(), 1);
    assert_eq!(slices[0]["id"].as_str(), Some("two"));
    // the new numbering would call it stack/1-two: its open PR's branch is kept
    assert_eq!(slices[0]["head"].as_str(), Some("stack/2-two"));
    assert!(slices[0].get("base").is_none());
    assert_eq!(t["meta"]["base"].as_str(), Some("main"));
    // iced on the rebased wip, and the landed slice's pin is gone
    ok(cake(p, &["ice", "--check"]));
    assert!(!p.join("cake.pins").exists());
}

#[test]
fn a_slice_based_on_a_landed_one_stands_on_what_that_one_stood_on() {
    let plan = "[meta]\nbase = 'main'\n\n[[slice]]\nid = 'a'\ntitle = 'a'\ntake = ['a']\n\n[[slice]]\nid = 'b'\ntitle = 'b'\ntake = ['b']\n\n[[slice]]\nid = 'c'\ntitle = 'c'\nbase = 'a'\ntake = ['c']\n\n[[slice]]\nid = 'd'\ntitle = 'd'\nbase = 'b'\ntake = ['d']\n\n[fridge]\ntake = []\n";
    let out = cake_core::sync::shrink(
        plan,
        &["a".into(), "b".into()],
        "origin/main",
        Some("main"),
        &Default::default(),
    )
    .unwrap();
    let t: toml::Table = toml::from_str(&out).unwrap();
    let s = t["slice"].as_array().unwrap();
    let ids: Vec<&str> = s.iter().map(|x| x["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["c", "d"]);
    // c stood on a, which stood on the base: c starts the plan, on the base
    assert!(s[0].get("base").is_none());
    // d stood on b, which stood on a, on the base: d is its own chain on the trunk, the branch
    // GitHub has (origin/main is only the ref git has for it)
    assert_eq!(s[1]["base"].as_str(), Some("main"));
    assert_eq!(t["meta"]["base"].as_str(), Some("origin/main"));
    assert_eq!(t["meta"]["trunk"].as_str(), Some("main"));
    // every slice landed: nothing is left to plan
    let e = cake_core::sync::shrink(
        plan,
        &["a", "b", "c", "d"].map(String::from),
        "main",
        None,
        &Default::default(),
    );
    assert!(format!("{:#}", e.unwrap_err()).contains("the cake is eaten"));
}

#[test]
fn a_slice_is_landed_when_main_has_its_hunks_and_changed_the_same_file_elsewhere() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    git(p, &["init", "-q", "-b", "main"]);
    git(p, &["config", "user.email", "t@t"]);
    git(p, &["config", "user.name", "t"]);
    let lines = |edit: &dyn Fn(usize) -> Option<String>| -> String {
        (1..=30)
            .map(|i| edit(i).unwrap_or_else(|| format!("line {i}\n")))
            .collect()
    };
    write(p, "a.txt", &lines(&|_| None));
    write(p, "b.txt", "b\n");
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "base"]);
    git(p, &["checkout", "-q", "-b", "wip"]);
    write(
        p,
        "a.txt",
        &lines(&|i| (i == 5).then(|| "line 5, the slice's\n".into())),
    );
    write(p, "b.txt", "b on the wip\n");
    git(p, &["commit", "-qam", "wip"]);
    write(
        p,
        "plan.toml",
        "[meta]\nbase = 'main'\n[[slice]]\nid = 'one'\ntitle = 'one'\ntake = ['a.txt']\n[[slice]]\nid = 'two'\ntitle = 'two'\ntake = ['b.txt']\n[fridge]\ntake = []\n",
    );
    ok(cake(p, &["ice"]));
    // main lands one, and someone else edits a.txt far from its hunk
    git(p, &["checkout", "-q", "main"]);
    write(
        p,
        "a.txt",
        &lines(&|i| match i {
            5 => Some("line 5, the slice's\n".into()),
            25 => Some("line 25, main's own\n".into()),
            _ => None,
        }),
    );
    git(p, &["commit", "-qam", "land one; and more"]);
    let out = ok(cake(p, &["sync"]));
    assert!(
        out.contains("landed one: main has its hunks (and changes of its own around them)"),
        "{out}"
    );
    assert!(out.contains("open   two: main differs at b.txt"), "{out}");
}

#[test]
fn a_sync_onto_a_remote_tracking_ref_names_its_branch_as_the_trunk_so_the_plan_still_serves() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    git(p, &["init", "-q", "-b", "main"]);
    git(p, &["config", "user.email", "t@t"]);
    git(p, &["config", "user.name", "t"]);
    for f in ["a.txt", "b.txt", "c.txt"] {
        write(p, f, &format!("{f} at the base\n"));
    }
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "base"]);
    git(p, &["checkout", "-q", "-b", "wip"]);
    for f in ["a.txt", "b.txt", "c.txt"] {
        write(p, f, &format!("{f} on the wip\n"));
    }
    git(p, &["commit", "-qam", "wip"]);
    write(p, "plan.toml", PLAN);
    ok(cake(p, &["ice"]));
    // one lands on GitHub's main; the clone sees it as origin/main (as `cake watch` syncs)
    git(p, &["checkout", "-q", "main"]);
    write(p, "a.txt", "a.txt on the wip\n");
    git(p, &["commit", "-qam", "land one"]);
    git(p, &["update-ref", "refs/remotes/origin/main", "main"]);
    git(p, &["checkout", "-q", "-B", "wip", "origin/main"]);
    for f in ["b.txt", "c.txt"] {
        write(p, f, &format!("{f} on the wip\n"));
    }
    git(p, &["commit", "-qam", "wip, rebased"]);

    let out = ok(cake(p, &["sync", "--apply", "--onto", "origin/main"]));
    assert!(out.contains("dropped one"), "{out}");
    let plan = std::fs::read_to_string(p.join("plan.toml")).unwrap();
    let t: toml::Table = toml::from_str(&plan).unwrap();
    assert_eq!(t["meta"]["base"].as_str(), Some("origin/main"), "{plan}");
    // origin/main is a ref git has, not a branch GitHub has: PRs on it go into main
    assert_eq!(t["meta"]["trunk"].as_str(), Some("main"), "{plan}");
    let o = cake(p, &["serve", "pr", "--github-repo", "o/r", "--dry-run"]);
    assert!(
        o.status.success(),
        "the shrunk plan serves: {}",
        String::from_utf8_lossy(&o.stderr)
    );
}
