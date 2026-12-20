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

fn fails(o: Output) -> String {
    assert!(
        !o.status.success(),
        "{}",
        String::from_utf8_lossy(&o.stdout)
    );
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn push_to(w: &World, to: &str, topic: &str) -> Output {
    let repo = path(&w.work);
    cake(
        w,
        &[
            "queue", "push", "--repo", repo, "--to", to, "--lane", "cake", "--topic", topic,
            "--apply",
        ],
    )
}

#[test]
fn a_flag_is_read_only_in_its_place() {
    let w = world();
    commit(&w, "a");
    let (repo, to) = (path(&w.work), path(&w.queue));
    let head = ["queue", "push", "--repo", repo, "--to", to, "--lane", "cake"];
    // `--apply` where a value belongs is a flag without a value, and it enables nothing; a
    // flag given twice and a word that is no flag are errors too
    for tail in [
        vec!["--topic", "--apply"],
        vec!["--topic", "t", "--base", "--apply"],
        vec!["--topic", "t", "--apply", "--apply"],
        vec!["--topic", "t", "--topic", "u", "--apply"],
        vec!["--topic", "t", "--apply", "now"],
    ] {
        let args: Vec<&str> = head.iter().copied().chain(tail.iter().copied()).collect();
        let said = fails(cake(&w, &args));
        assert!(said.contains("nothing was done"), "{tail:?}: {said}");
    }
    assert_eq!(list(&w).as_array().unwrap().len(), 0);
}

#[test]
fn the_place_is_resolved_and_asked_before_anything_is_sent() {
    let w = world();
    let head = commit(&w, "a");
    // a remote's name for the queue is the queue
    ok(git(&w, &["remote", "add", "q", path(&w.queue)]));
    ok(push_to(&w, "q", "named"));
    assert_eq!(list(&w)[0]["head"], head.as_str());
    // a remote's name, and a rewritten URL, for GitHub are GitHub
    ok(git(&w, &["remote", "add", "hub", "https://github.com/o/r.git"]));
    ok(git(&w, &["config", "url.https://github.com/.insteadOf", "hub:"]));
    for to in ["hub", "hub:o/r.git"] {
        let said = fails(push_to(&w, to, "t"));
        assert!(said.contains("is GitHub"), "{to}: {said}");
    }
    // a repository without the mark is not a queue
    let plain = w.root.join("plain.git");
    ok(git(&w, &["init", "-q", "--bare", path(&plain)]));
    let said = fails(push_to(&w, path(&plain), "t"));
    assert!(said.contains("is not a cake queue"), "{said}");
    // a push rewrite would send the push elsewhere than the reads
    let key = format!("url.{}.pushInsteadOf", path(&plain));
    ok(git(&w, &["config", &key, path(&w.queue)]));
    let said = fails(push_to(&w, path(&w.queue), "t"));
    assert!(said.contains("pushinsteadof"), "{said}");
    assert_eq!(list(&w).as_array().unwrap().len(), 1);
}

#[test]
fn the_hooks_hold_under_another_hooks_path_and_only_a_commit_is_queued() {
    let w = world();
    // the user's configuration names another hooks directory: the queue's own still run
    let elsewhere = w.root.join("no-hooks");
    std::fs::write(
        w.root.join("home").join(".gitconfig"),
        format!("[core]\n\thooksPath = {}\n", path(&elsewhere)),
    )
    .unwrap();
    commit(&w, "a");
    let to = path(&w.queue);
    let branch = git(&w, &["push", "-q", to, "HEAD:refs/heads/x"]);
    assert!(!branch.status.success());
    // a tag and a tree are not commits
    ok(git(&w, &["tag", "-a", "v1", "-m", "v1"]));
    for what in ["refs/tags/v1:refs/queue/cake/tagged", "HEAD^{tree}:refs/queue/cake/tree"] {
        assert!(!git(&w, &["push", "-q", to, what]).status.success(), "{what}");
    }
    assert_eq!(list(&w).as_array().unwrap().len(), 0);
    // and a commit still is
    ok(push(&w, "cake", "t"));
    assert_eq!(list(&w).as_array().unwrap().len(), 1);
    // the queue's own setting, moved away: the listing says the rules do not hold
    ok(git(&w, &["--git-dir", to, "config", "core.hooksPath", path(&elsewhere)]));
    let o = cake(&w, &["queue", "list", "--dir", to, "--json"]);
    assert!(fails(o).contains("does not hold its rules"));
}

#[test]
fn a_head_the_log_does_not_record_is_listed_as_unlogged() {
    let w = world();
    commit(&w, "a");
    ok(push(&w, "cake", "t"));
    assert_eq!(list(&w)[0]["state"], "queued");
    std::fs::write(w.queue.join("queue.jsonl"), "").unwrap();
    let rows = list(&w);
    assert_eq!(rows[0]["state"], "unlogged");
    assert_eq!(rows[0]["base"], serde_json::Value::Null);
}

#[test]
fn a_topic_another_lane_claimed_is_refused_before_any_ref_is_there() {
    // what a push meets when another lane's push is between its check and its ref
    let w = world();
    commit(&w, "a");
    std::fs::create_dir_all(w.queue.join("claims")).unwrap();
    std::fs::write(w.queue.join("claims").join("t"), "home\n").unwrap();
    let said = fails(push(&w, "cake", "t"));
    assert!(said.contains("the lane `home`"), "{said}");
    assert_eq!(list(&w).as_array().unwrap().len(), 0);
    // the claim is still the other lane's
    let claim = std::fs::read_to_string(w.queue.join("claims").join("t")).unwrap();
    assert_eq!(claim, "home\n");
}
