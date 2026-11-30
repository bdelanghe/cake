//! `cake stand`: move the wip onto its stand, with proof. Every test builds throwaway repos in a
//! temp dir: a bare `origin.git`, a `seed` clone that plays everyone else, and a `work` clone that
//! is the owner's checkout.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

const ENV: [(&str, &str); 6] = [
    ("GIT_AUTHOR_NAME", "t"),
    ("GIT_AUTHOR_EMAIL", "t@example.com"),
    ("GIT_COMMITTER_NAME", "t"),
    ("GIT_COMMITTER_EMAIL", "t@example.com"),
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ("GIT_CONFIG_NOSYSTEM", "1"),
];

fn git(d: &Path, a: &[&str]) -> String {
    let o = Command::new("git")
        .arg("-C")
        .arg(d)
        .args(a)
        .envs(ENV)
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

fn commit(d: &Path, f: &str, text: &str, msg: &str) -> String {
    write(d, f, text);
    git(d, &["add", f]);
    git(d, &["commit", "-q", "-m", msg]);
    git(d, &["rev-parse", "HEAD"])
}

fn cake(work: &Path, a: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_cake"))
        .current_dir(work)
        .arg("stand")
        .args(a)
        .args(["--repo", "."])
        .args(["--now", "1795953600"]) // 2026-11-29T12:00:00Z
        .envs(ENV)
        .output()
        .unwrap()
}

fn json(work: &Path, a: &[&str]) -> (bool, Value) {
    let mut v = a.to_vec();
    v.push("--json");
    let o = cake(work, &v);
    let out = String::from_utf8_lossy(&o.stdout);
    let j = serde_json::from_str(out.trim())
        .unwrap_or_else(|e| panic!("{e}: {out} / {}", String::from_utf8_lossy(&o.stderr)));
    (o.status.success(), j)
}

struct W {
    _t: tempfile::TempDir,
    seed: PathBuf,
    work: PathBuf,
}

/// origin: main = base (a, b, c); wip/bob = base + w1 (a) + w2 (b), pushed. `work` is a clone on
/// wip/bob. Nothing has moved on main yet.
fn world() -> W {
    let t = tempfile::tempdir().unwrap();
    let origin = t.path().join("origin.git");
    let seed = t.path().join("seed");
    let work = t.path().join("work");
    git(
        t.path(),
        &[
            "init",
            "-q",
            "--bare",
            "-b",
            "main",
            origin.to_str().unwrap(),
        ],
    );
    git(
        t.path(),
        &["init", "-q", "-b", "main", seed.to_str().unwrap()],
    );
    git(
        &seed,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    commit(&seed, "a.txt", "a\n", "base a");
    commit(&seed, "b.txt", "b\n", "base b");
    commit(&seed, "c.txt", "c\n", "base c");
    git(&seed, &["push", "-q", "origin", "main"]);
    git(&seed, &["checkout", "-q", "-b", "wip/bob"]);
    commit(&seed, "a.txt", "a\nwip a\n", "wip: a");
    commit(&seed, "b.txt", "b\nwip b\n", "wip: b");
    git(&seed, &["push", "-q", "origin", "wip/bob"]);
    git(
        t.path(),
        &[
            "clone",
            "-q",
            origin.to_str().unwrap(),
            work.to_str().unwrap(),
        ],
    );
    git(&work, &["checkout", "-q", "wip/bob"]);
    W { _t: t, seed, work }
}

impl W {
    fn fetch(&self) {
        git(&self.work, &["fetch", "-q", "origin"]);
    }
    /// main moves: a new file, and a cherry-pick of the wip's first commit (it "landed")
    fn main_moves(&self, landed: bool) {
        git(&self.seed, &["checkout", "-q", "main"]);
        commit(&self.seed, "d.txt", "d\n", "main: d");
        if landed {
            let w1 = git(&self.seed, &["rev-parse", "wip/bob~1"]);
            git(&self.seed, &["cherry-pick", &w1]);
        }
        git(&self.seed, &["push", "-q", "origin", "main"]);
        self.fetch();
    }
    fn refs(&self) -> String {
        git(
            &self.work,
            &[
                "for-each-ref",
                "--format=%(refname) %(objectname)",
                "refs/heads",
            ],
        )
    }
}

fn classes(j: &Value) -> Vec<String> {
    j["proof"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["class"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn equal_local_and_remote_is_clean_with_nothing_to_prove() {
    let w = world();
    w.main_moves(false);
    let (ok, j) = json(&w.work, &[]);
    assert!(ok, "{j}");
    assert_eq!(j["local_tip"], j["remote_tip"]);
    assert_eq!(j["proof"].as_array().unwrap().len(), 0);
    assert_eq!(j["proven"], true);
    assert_eq!(
        j["local_vs_remote"],
        serde_json::json!({"ahead": 0, "behind": 0})
    );
    assert_eq!(
        j["remote_vs_stand"],
        serde_json::json!({"ahead": 2, "behind": 1})
    );
    assert_eq!(j["stand"], "origin/main");
    assert_eq!(j["rebase"]["replay"].as_array().unwrap().len(), 2);
}

#[test]
fn stale_local_with_patch_equal_commits_is_proven_and_replaced() {
    let w = world();
    // the remote wip is rebased onto a moved main and force-pushed; the local copy is the old one
    w.main_moves(false);
    git(&w.seed, &["checkout", "-q", "wip/bob"]);
    git(&w.seed, &["rebase", "-q", "origin/main"]);
    git(&w.seed, &["push", "-q", "--force", "origin", "wip/bob"]);
    w.fetch();
    let old = git(&w.work, &["rev-parse", "wip/bob"]);
    let (ok, j) = json(&w.work, &[]);
    assert!(ok, "{j}");
    assert_eq!(classes(&j), ["patch-equal", "patch-equal"]);
    assert_eq!(j["proof"][0]["counterpart"]["on"], "remote-wip");
    assert_eq!(j["proven"], true);
    assert_eq!(j["rebase"]["source"], "remote");
    // plain text says it too
    let o = cake(&w.work, &[]);
    assert!(o.status.success());
    assert!(String::from_utf8_lossy(&o.stdout).contains("proven: every local-only commit"));
    // apply: the local wip becomes the remote wip, the old tip is kept
    let (ok, j) = json(&w.work, &["--apply"]);
    assert!(ok, "{j}");
    let a = &j["applied"];
    assert_eq!(a["old_tip"], old);
    assert_eq!(
        git(&w.work, &["rev-parse", a["backup"].as_str().unwrap()]),
        old
    );
    assert_eq!(
        git(&w.work, &["rev-parse", "wip/bob"]),
        git(&w.work, &["rev-parse", "origin/wip/bob"])
    );
}

#[test]
fn a_truly_unmatched_local_commit_is_named_and_apply_refuses() {
    let w = world();
    // local and remote diverge: the remote wip gets r1, the local one gets u1 that exists nowhere
    git(&w.seed, &["checkout", "-q", "wip/bob"]);
    commit(&w.seed, "r.txt", "r\n", "remote only");
    git(&w.seed, &["push", "-q", "origin", "wip/bob"]);
    let u1 = commit(&w.work, "u.txt", "u\n", "local only");
    w.main_moves(false);
    let (ok, j) = json(&w.work, &[]);
    assert!(!ok, "unmatched must exit nonzero");
    assert_eq!(classes(&j), ["unmatched"]);
    assert_eq!(j["proof"][0]["commit"], u1);
    assert_eq!(j["proven"], false);
    let before = w.refs();
    let o = cake(&w.work, &["--apply"]);
    assert!(!o.status.success());
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(
        text.contains("UNMATCHED") && text.contains("local only"),
        "{text}"
    );
    assert_eq!(w.refs(), before, "a refusal changes nothing");
}

#[test]
fn an_unpushed_commit_on_top_of_the_remote_wip_is_carried_not_lost() {
    let w = world();
    let u1 = commit(&w.work, "u.txt", "u\n", "unpushed");
    w.main_moves(false);
    let (ok, j) = json(&w.work, &[]);
    assert!(!ok, "unmatched still exits nonzero");
    assert_eq!(j["rebase"]["source"], "local");
    let (ok, j) = json(&w.work, &["--apply"]);
    assert!(ok, "{j}");
    // the rebased wip still holds the unpushed change
    assert_eq!(git(&w.work, &["show", "HEAD:u.txt"]), "u");
    assert_ne!(git(&w.work, &["rev-parse", "HEAD"]), u1);
}

#[test]
fn uncommitted_changes_are_reported_and_refused() {
    let w = world();
    w.main_moves(false);
    write(&w.work, "a.txt", "a\ndirty\n");
    write(&w.work, "new.txt", "n\n");
    let (ok, j) = json(&w.work, &[]);
    assert!(!ok);
    assert_eq!(j["uncommitted"][0]["tracked"], 1);
    assert_eq!(j["uncommitted"][0]["untracked"], 1);
    let before = w.refs();
    let o = cake(&w.work, &["--apply"]);
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stdout).contains("uncommitted changes"));
    assert_eq!(w.refs(), before);
    assert_eq!(
        std::fs::read_to_string(w.work.join("a.txt")).unwrap(),
        "a\ndirty\n"
    );
}

#[test]
fn a_wip_behind_the_stand_is_rebased_and_what_landed_drops() {
    let w = world();
    w.main_moves(true); // main has d.txt and the same patch as `wip: a`
    let old = git(&w.work, &["rev-parse", "HEAD"]);
    let (ok, j) = json(&w.work, &[]);
    assert!(ok, "{j}");
    assert_eq!(j["rebase"]["dropped"].as_array().unwrap().len(), 1);
    assert_eq!(j["rebase"]["dropped"][0]["subject"], "wip: a");
    assert_eq!(j["rebase"]["replay"].as_array().unwrap().len(), 1);
    assert_eq!(j["rebase"]["tree_matches"], true);
    assert_eq!(
        j["local_vs_stand"],
        serde_json::json!({"ahead": 2, "behind": 2})
    );
    // a dry run changes nothing, and leaves no worktree behind
    assert_eq!(git(&w.work, &["rev-parse", "HEAD"]), old);
    assert_eq!(git(&w.work, &["worktree", "list"]).lines().count(), 1);

    let (ok, j) = json(&w.work, &["--apply"]);
    assert!(ok, "{j}");
    let a = &j["applied"];
    let new = git(&w.work, &["rev-parse", "HEAD"]);
    assert_eq!(a["new_tip"], new);
    // the backup is the old tip, nothing deleted
    assert!(
        a["backup"]
            .as_str()
            .unwrap()
            .starts_with("backup/wip-20261129-120000")
    );
    assert_eq!(
        git(&w.work, &["rev-parse", a["backup"].as_str().unwrap()]),
        old
    );
    // one commit on top of the stand; the checkout is on the wip, clean, with main's file
    assert_eq!(
        git(&w.work, &["rev-list", "--count", "origin/main..wip/bob"]),
        "1"
    );
    assert_eq!(
        git(&w.work, &["rev-parse", "--abbrev-ref", "HEAD"]),
        "wip/bob"
    );
    assert_eq!(git(&w.work, &["status", "--porcelain"]), "");
    assert!(w.work.join("d.txt").exists());
    // the invariant, checked here independently: the tree is the three-way merge of old wip and stand
    let merged = git(
        &w.work,
        &["merge-tree", "--write-tree", &old, "origin/main"],
    );
    assert_eq!(git(&w.work, &["rev-parse", "HEAD^{tree}"]), merged);
    // the push and the cake follow-ups are printed, not run
    let nd = a["not_done"].as_array().unwrap();
    assert!(
        nd[0]
            .as_str()
            .unwrap()
            .starts_with("git push --force-with-lease=wip/bob:")
    );
    assert!(nd.iter().any(|x| {
        x.as_str()
            .unwrap()
            .contains("cake sync --onto origin/main --apply")
    }));
    assert_eq!(
        git(&w.work, &["rev-parse", "origin/wip/bob"]),
        git(&w.seed, &["rev-parse", "origin/wip/bob"]),
        "nothing was pushed"
    );
}

#[test]
fn a_predicted_conflict_is_named_and_apply_changes_nothing() {
    let w = world();
    // main edits the line the wip's second commit also edits
    git(&w.seed, &["checkout", "-q", "main"]);
    commit(&w.seed, "b.txt", "b\nmain b\n", "main: b");
    git(&w.seed, &["push", "-q", "origin", "main"]);
    w.fetch();
    let before = w.refs();
    let (ok, j) = json(&w.work, &[]);
    assert!(!ok);
    let c = &j["rebase"]["conflicts"];
    assert_eq!(c[0]["kind"], "rebase");
    assert_eq!(c[0]["files"][0], "b.txt");
    let o = cake(&w.work, &["--apply"]);
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stdout).contains("predicted rebase conflict"));
    assert_eq!(w.refs(), before);
    assert_eq!(git(&w.work, &["status", "--porcelain"]), "");
    assert_eq!(git(&w.work, &["worktree", "list"]).lines().count(), 1);
}

#[test]
fn applying_twice_is_a_no_op_the_second_time() {
    let w = world();
    w.main_moves(true);
    let (ok, _) = json(&w.work, &["--apply"]);
    assert!(ok);
    let before = w.refs();
    let (ok, j) = json(&w.work, &["--apply"]);
    assert!(ok, "{j}");
    assert_eq!(j["rebase"]["noop"], true);
    assert!(j["applied"].is_null());
    assert_eq!(w.refs(), before, "no second backup, no movement");
}

#[test]
fn json_shape() {
    let w = world();
    w.main_moves(false);
    let (_, j) = json(&w.work, &[]);
    for k in [
        "repo",
        "wip",
        "remote",
        "stand",
        "stand_tip",
        "remote_tip",
        "local_tip",
        "remote_vs_stand",
        "local_vs_stand",
        "local_vs_remote",
        "proof",
        "proven",
        "uncommitted",
        "unpushed_elsewhere",
        "rebase",
        "refusals",
        "clean",
        "applied",
    ] {
        assert!(j.get(k).is_some(), "missing {k}: {j}");
    }
    for k in [
        "noop",
        "source",
        "source_tip",
        "replay",
        "dropped",
        "predicted_tip",
        "predicted_tree",
        "merge_tree",
        "tree_matches",
        "conflicts",
    ] {
        assert!(j["rebase"].get(k).is_some(), "rebase.{k}");
    }
    assert_eq!(j["wip"], "wip/bob");
}

#[test]
fn other_unpushed_branches_and_worktrees_are_listed() {
    let w = world();
    w.main_moves(false);
    git(&w.work, &["branch", "side", "wip/bob"]);
    git(&w.work, &["checkout", "-q", "side"]);
    commit(&w.work, "s.txt", "s\n", "side work");
    git(&w.work, &["checkout", "-q", "wip/bob"]);
    let (_, j) = json(&w.work, &[]);
    let s = &j["unpushed_elsewhere"][0];
    assert_eq!(s["kind"], "branch");
    assert_eq!(s["name"], "side");
    assert_eq!(s["commits"], 1);
}

#[test]
fn a_wip_with_no_remote_copy_is_proven_against_the_stand_only() {
    let w = world();
    w.main_moves(true);
    git(&w.work, &["checkout", "-q", "-b", "wip/new", "wip/bob"]);
    let (ok, j) = json(&w.work, &["--wip", "wip/new"]);
    assert!(!ok);
    assert!(j["remote_tip"].is_null());
    // `wip: a` is on the stand by patch-id, `wip: b` is nowhere
    assert_eq!(classes(&j), ["patch-equal", "unmatched"]);
    assert_eq!(j["proof"][0]["counterpart"]["on"], "stand");
}
