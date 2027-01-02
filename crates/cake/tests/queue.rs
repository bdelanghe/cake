//! `cake queue`, offline: a queue made by `cake queue init` in a temporary directory, and a
//! clone beside it that queues its HEAD with `cake queue push`.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct World {
    _d: tempfile::TempDir,
    root: PathBuf,
    queue: PathBuf,
    work: PathBuf,
}

fn git(w: &World, a: &[&str]) -> Output {
    Command::new("git")
        .arg("-C")
        .arg(&w.work)
        .args(a)
        .env("HOME", w.root.join("home"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
        .output()
        .unwrap()
}

fn ok(o: Output) -> String {
    assert!(
        o.status.success(),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

fn cake(w: &World, a: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_cake"))
        .current_dir(&w.root)
        .env("HOME", w.root.join("home"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("CHITIN_TITLE", "work-cake")
        .args(a)
        .output()
        .unwrap()
}

fn commit(w: &World, file: &str) -> String {
    std::fs::write(w.work.join(file), file).unwrap();
    ok(git(w, &["add", "-A"]));
    ok(git(w, &["commit", "-q", "-m", file]));
    ok(git(w, &["rev-parse", "HEAD"]))
}

/// A queue, and a clone with one commit.
fn world() -> World {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().to_path_buf();
    let w = World {
        _d: d,
        queue: root.join("queue.git"),
        work: root.join("work"),
        root,
    };
    std::fs::create_dir_all(w.root.join("home")).unwrap();
    std::fs::create_dir_all(&w.work).unwrap();
    ok(git(&w, &["init", "-q"]));
    ok(cake(&w, &["queue", "init", "--dir", path(&w.queue)]));
    w
}

fn path(p: &Path) -> &str {
    p.to_str().unwrap()
}

fn push(w: &World, lane: &str, topic: &str) -> Output {
    let (repo, to) = (path(&w.work), path(&w.queue));
    cake(
        w,
        &[
            "queue", "push", "--repo", repo, "--to", to, "--lane", lane, "--topic", topic,
            "--apply",
        ],
    )
}

fn list(w: &World) -> serde_json::Value {
    let o = cake(w, &["queue", "list", "--dir", path(&w.queue), "--json"]);
    serde_json::from_str(&ok(o)).unwrap()
}

#[test]
fn a_lane_queues_its_head_and_the_listing_shows_it() {
    let w = world();
    assert_eq!(list(&w).as_array().unwrap().len(), 0);
    let first = commit(&w, "a");
    ok(push(&w, "cake", "fix-one"));
    let rows = list(&w);
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert_eq!(rows[0]["lane"], "cake");
    assert_eq!(rows[0]["topic"], "fix-one");
    assert_eq!(rows[0]["head"], first.as_str());
    assert_eq!(rows[0]["base"], "main");
    assert_eq!(rows[0]["state"], "queued");
    assert_eq!(rows[0]["by"], "work-cake");
    // a fast-forward of the queued head is taken, and the log keeps both lines
    let second = commit(&w, "b");
    ok(push(&w, "cake", "fix-one"));
    assert_eq!(list(&w)[0]["head"], second.as_str());
    let log = std::fs::read_to_string(w.queue.join("queue.jsonl")).unwrap();
    assert_eq!(log.lines().count(), 2);
    assert!(log.lines().nth(1).unwrap().contains(&first), "{log}");
}

#[test]
fn a_rewritten_head_another_lanes_topic_and_a_branch_are_refused() {
    let w = world();
    commit(&w, "a");
    let queued = commit(&w, "b");
    ok(push(&w, "cake", "fix-one"));
    // the same topic from another lane
    let other = push(&w, "home", "fix-one");
    assert!(!other.status.success());
    let said = String::from_utf8_lossy(&other.stderr).into_owned();
    assert!(said.contains("the lane `cake`"), "{said}");
    // a head that is not a fast-forward of the queued one
    ok(git(&w, &["commit", "-q", "--amend", "-m", "b again"]));
    assert!(!push(&w, "cake", "fix-one").status.success());
    // a branch, pushed with git itself
    let branch = git(&w, &["push", "-q", path(&w.queue), "HEAD:refs/heads/x"]);
    assert!(!branch.status.success());
    // a delete, pushed with git itself
    let delete = git(&w, &["push", "-q", path(&w.queue), ":refs/queue/cake/fix-one"]);
    assert!(!delete.status.success());
    // nothing moved and nothing was added
    let rows = list(&w);
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert_eq!(rows[0]["head"], queued.as_str());
}

#[test]
fn a_dry_run_sends_nothing_and_github_a_trunk_and_a_wip_are_never_queued() {
    let w = world();
    commit(&w, "a");
    let (repo, to) = (path(&w.work), path(&w.queue));
    let dry = cake(
        &w,
        &[
            "queue", "push", "--repo", repo, "--to", to, "--lane", "cake", "--topic", "t",
        ],
    );
    let said = ok(dry);
    assert!(said.starts_with("would push: git "), "{said}");
    assert!(!said.contains("force"), "{said}");
    assert_eq!(list(&w).as_array().unwrap().len(), 0);
    for (to, topic) in [
        ("https://github.com/o/r.git", "t"),
        (to, "main"),
        (to, "wip/x"),
    ] {
        let o = cake(
            &w,
            &[
                "queue", "push", "--repo", repo, "--to", to, "--lane", "cake", "--topic", topic,
                "--apply",
            ],
        );
        assert!(!o.status.success(), "{to} {topic}");
    }
    assert_eq!(list(&w).as_array().unwrap().len(), 0);
}
