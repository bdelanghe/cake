//! `cake stand`: move the wip onto its stand, with proof. Every test builds throwaway repos in a
//! temp dir: a bare `origin.git`, a `seed` clone that plays everyone else, and a `work` clone that
//! is the owner's checkout.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

const ENV: [(&str, &str); 7] = [
    ("GIT_AUTHOR_NAME", "t"),
    ("GIT_AUTHOR_EMAIL", "t@example.com"),
    ("GIT_COMMITTER_NAME", "t"),
    ("GIT_COMMITTER_EMAIL", "t@example.com"),
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ("GIT_CONFIG_NOSYSTEM", "1"),
    // never the host's state folder: an applied stand asks for fresh shop snapshots there
    ("XDG_STATE_HOME", concat!(env!("CARGO_TARGET_TMPDIR"), "/xdg-state")),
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

/// `*.qual merge=union` in .gitattributes: cake's own merge keeps both sides, but GitHub merges
/// with no merge driver, calls the pull request conflicting and runs no pull_request workflow.
/// The stand says so and names the file, as information. The replay and the merge put the two
/// sides in a different order, so the tree check refuses, names the file, and nothing changes.
#[test]
fn a_conflict_only_github_sees_is_named_and_apply_changes_nothing() {
    let w = world();
    git(&w.seed, &["checkout", "-q", "main"]);
    commit(&w.seed, ".gitattributes", "*.qual merge=union\n", "union for qual");
    commit(&w.seed, "r.qual", "1\n", "qual");
    git(&w.seed, &["push", "-q", "origin", "main"]);
    git(&w.seed, &["checkout", "-q", "wip/bob"]);
    git(&w.seed, &["rebase", "-q", "main"]);
    commit(&w.seed, "r.qual", "1\nwip\n", "wip: qual");
    git(&w.seed, &["push", "-q", "-f", "origin", "wip/bob"]);
    git(&w.seed, &["checkout", "-q", "main"]);
    commit(&w.seed, "r.qual", "1\nmain\n", "main: qual");
    git(&w.seed, &["push", "-q", "origin", "main"]);
    w.fetch();
    git(&w.work, &["reset", "-q", "--hard", "origin/wip/bob"]);
    let before = w.refs();
    let (ok, j) = json(&w.work, &[]);
    assert!(!ok, "{j}");
    assert_eq!(j["rebase"]["github_conflicts"], serde_json::json!(["r.qual"]), "{j}");
    let refusals = j["refusals"].to_string();
    // GitHub's view is information, not a refusal: the stood branch would contain the stand
    assert!(!refusals.contains("GitHub"), "{j}");
    assert_eq!(j["rebase"]["tree_matches"], false, "{j}");
    assert_eq!(j["rebase"]["tree_differs"], serde_json::json!(["r.qual"]), "{j}");
    assert!(refusals.contains("they differ in r.qual"), "{j}");
    let o = cake(&w.work, &["--apply"]);
    assert!(!o.status.success());
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(out.contains("GitHub calls the branch as it is now conflicting in r.qual"), "{out}");
    assert_eq!(w.refs(), before);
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
        "tree_differs",
        "github_conflicts",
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

// ---- the consultant's data-safety blockers on PR #110 (each of these failed before the fix)

/// A diverged pair: the remote wip got `r.txt`; the local wip got `local.txt`-style work given by
/// the caller. Both start from `world()`.
fn diverge_remote(w: &W, file: &str, text: &str, msg: &str) {
    git(&w.seed, &["checkout", "-q", "wip/bob"]);
    commit(&w.seed, file, text, msg);
    git(&w.seed, &["push", "-q", "origin", "wip/bob"]);
    w.fetch();
}

#[test]
fn indentation_only_difference_is_not_patch_equal() {
    let w = world();
    // both sides start from the same python file, then indent the new line differently
    commit(
        &w.seed,
        "p.py",
        "def f():\n    if x:\n        a()\n",
        "add p.py",
    );
    git(&w.seed, &["push", "-q", "origin", "wip/bob"]);
    git(&w.work, &["pull", "-q", "--ff-only"]);
    commit(
        &w.work,
        "p.py",
        "def f():\n    if x:\n        a()\n        FIX()\n",
        "fix inside the if",
    );
    w.main_moves(false);
    git(&w.seed, &["checkout", "-q", "wip/bob"]);
    commit(
        &w.seed,
        "p.py",
        "def f():\n    if x:\n        a()\nFIX()\n",
        "other",
    );
    git(&w.seed, &["push", "-q", "origin", "wip/bob"]);
    w.fetch();
    let (ok, j) = json(&w.work, &[]);
    assert!(!ok);
    assert_eq!(
        classes(&j),
        ["unmatched"],
        "whitespace is not equality: {j}"
    );
    let before = w.refs();
    let o = cake(&w.work, &["--apply"]);
    assert!(!o.status.success());
    assert_eq!(w.refs(), before);
}

#[test]
fn different_binary_content_is_not_patch_equal() {
    let w = world();
    std::fs::write(w.seed.join("bin.dat"), b"\x00\x01base").unwrap();
    git(&w.seed, &["add", "bin.dat"]);
    git(&w.seed, &["commit", "-q", "-m", "add bin"]);
    git(&w.seed, &["push", "-q", "origin", "wip/bob"]);
    git(&w.work, &["pull", "-q", "--ff-only"]);
    std::fs::write(w.work.join("bin.dat"), b"\x00\x01LOCAL-PRECIOUS").unwrap();
    git(&w.work, &["commit", "-q", "-am", "change bin"]);
    std::fs::write(w.seed.join("bin.dat"), b"\x00\x01remote-other").unwrap();
    git(&w.seed, &["commit", "-q", "-am", "other bin"]);
    git(&w.seed, &["push", "-q", "origin", "wip/bob"]);
    w.fetch();
    let (ok, j) = json(&w.work, &[]);
    assert!(!ok);
    assert_eq!(classes(&j), ["unmatched"], "{j}");
    assert!(!j["refusals"].as_array().unwrap().is_empty());
}

#[test]
fn a_commit_the_stand_landed_and_then_reverted_is_not_lost() {
    let w = world();
    commit(&w.work, "feat.txt", "feature\n", "feat");
    // the stand lands the same patch, then reverts it
    git(&w.seed, &["checkout", "-q", "main"]);
    commit(&w.seed, "feat.txt", "feature\n", "feat landed");
    git(&w.seed, &["revert", "--no-edit", "HEAD"]);
    git(&w.seed, &["push", "-q", "origin", "main"]);
    diverge_remote(&w, "r.txt", "r\n", "remote only");
    let (ok, j) = json(&w.work, &[]);
    assert!(!ok, "{j}");
    assert_eq!(
        classes(&j),
        ["patch-equal"],
        "the patch-id alone is fooled: {j}"
    );
    assert_eq!(j["rebase"]["local_content_missing"][0], "feat.txt");
    let before = w.refs();
    let o = cake(&w.work, &["--apply"]);
    assert!(!o.status.success());
    let text = String::from_utf8_lossy(&o.stdout).to_string();
    assert!(
        text.contains("feat.txt") && text.contains("refused"),
        "{text}"
    );
    assert!(!text.contains("dry run"));
    assert_eq!(w.refs(), before);
}

#[test]
fn a_bare_repo_moves_the_ref_and_reports_it() {
    let w = world();
    w.main_moves(false);
    let bare = w._t.path().join("bare.git");
    git(
        w._t.path(),
        &[
            "clone",
            "-q",
            "--bare",
            w._t.path().join("origin.git").to_str().unwrap(),
            bare.to_str().unwrap(),
        ],
    );
    git(
        &bare,
        &[
            "config",
            "remote.origin.fetch",
            "+refs/heads/*:refs/remotes/origin/*",
        ],
    );
    git(&bare, &["fetch", "-q", "origin"]);
    let (ok, j) = json(&bare, &["--wip", "wip/bob", "--apply"]);
    assert!(ok, "{j}");
    assert!(j["applied"].is_object(), "{j}");
    assert_eq!(
        git(&bare, &["rev-parse", "wip/bob"]),
        j["applied"]["new_tip"].as_str().unwrap()
    );
    assert!(
        j["applied"]["checkout"]
            .as_str()
            .unwrap()
            .contains("left as it was")
    );
}

#[test]
fn a_wip_worktree_in_the_middle_of_a_rebase_is_refused() {
    let w = world();
    w.main_moves(false);
    // stop the checkout in the middle of a rebase of wip/bob. No editor and no helper program:
    // `--exec` runs after the one replayed commit, and a failing exec stops the rebase there
    // (git's own shell runs `exit 1`). This test once used a perl one-liner as the sequence
    // editor, which the nix build's sandbox does not have.
    let o = Command::new("git")
        .arg("-C")
        .arg(&w.work)
        .args(["rebase", "-q", "--exec", "exit 1", "HEAD~1"])
        .envs(ENV)
        .output()
        .unwrap();
    assert!(
        git(&w.work, &["status"]).contains("rebase in progress"),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    let before = w.refs();
    let o = cake(&w.work, &["--wip", "wip/bob", "--apply"]);
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stdout).contains("middle of a rebase"));
    assert_eq!(w.refs(), before);
}

#[test]
fn a_detached_checkout_with_unpushed_work_is_never_switched() {
    let w = world();
    w.main_moves(false);
    git(&w.work, &["checkout", "-q", "--detach", "origin/main"]);
    let precious = commit(&w.work, "precious.txt", "p\n", "precious, detached");
    let old = git(&w.work, &["rev-parse", "wip/bob"]);
    let (ok, j) = json(&w.work, &["--wip", "wip/bob", "--apply"]);
    assert!(ok, "{j}");
    assert_ne!(
        git(&w.work, &["rev-parse", "wip/bob"]),
        old,
        "the ref moved"
    );
    assert_eq!(
        git(&w.work, &["rev-parse", "HEAD"]),
        precious,
        "the checkout did not"
    );
    assert_eq!(git(&w.work, &["rev-parse", "--abbrev-ref", "HEAD"]), "HEAD");
}

#[test]
fn an_ignored_file_the_result_would_overwrite_is_refused() {
    let w = world();
    std::fs::write(w.work.join(".git/info/exclude"), "secret.env\n").unwrap();
    write(&w.work, "secret.env", "LOCAL-SECRET\n");
    // the stand starts tracking that path
    git(&w.seed, &["checkout", "-q", "main"]);
    commit(
        &w.seed,
        "secret.env",
        "from main\n",
        "main tracks secret.env",
    );
    git(&w.seed, &["push", "-q", "origin", "main"]);
    w.fetch();
    let before = w.refs();
    let o = cake(&w.work, &["--apply"]);
    assert!(!o.status.success());
    let text = String::from_utf8_lossy(&o.stdout).to_string();
    assert!(
        text.contains("secret.env") && text.contains("overwrite"),
        "{text}"
    );
    assert_eq!(w.refs(), before);
    assert_eq!(
        std::fs::read_to_string(w.work.join("secret.env")).unwrap(),
        "LOCAL-SECRET\n"
    );
}

#[test]
fn wip_must_be_a_branch_name() {
    let w = world();
    for bad in ["HEAD~1", "HEAD", "-x"] {
        let o = cake(&w.work, &["--wip", bad]);
        assert!(!o.status.success(), "{bad}");
        assert!(
            String::from_utf8_lossy(&o.stderr).contains("not a branch name"),
            "{bad}"
        );
    }
}

#[test]
fn the_json_says_the_mode_and_stays_on_stdout() {
    let w = world();
    w.main_moves(false);
    let (_, j) = json(&w.work, &[]);
    assert_eq!(j["mode"], "dry-run");
    assert!(j["error"].is_null());
    let (ok, j) = json(&w.work, &["--apply"]);
    assert!(ok);
    assert_eq!(j["mode"], "apply");
}

// ---- second review of cake#110

fn main_adds(w: &W, f: impl FnOnce(&Path)) {
    git(&w.seed, &["checkout", "-q", "main"]);
    f(&w.seed);
    git(&w.seed, &["add", "-A"]);
    git(&w.seed, &["commit", "-q", "-m", "main adds"]);
    git(&w.seed, &["push", "-q", "origin", "main"]);
    w.fetch();
}

fn exclude(w: &W, line: &str) {
    let p = w.work.join(".git/info/exclude");
    let old = std::fs::read_to_string(&p).unwrap_or_default();
    std::fs::write(p, format!("{old}{line}\n")).unwrap();
}

fn refused_and_intact(w: &W, what: &str, path: &str, keep: &str) {
    let before = w.refs();
    let o = cake(&w.work, &["--apply"]);
    assert!(!o.status.success(), "{what}");
    let text = String::from_utf8_lossy(&o.stdout).to_string();
    assert!(
        text.contains(path) && text.contains("overwrite"),
        "{what}: {text}"
    );
    assert_eq!(w.refs(), before, "{what}");
    assert_eq!(
        std::fs::read_to_string(w.work.join(path)).unwrap_or_default(),
        keep,
        "{what}"
    );
}

#[test]
fn a_non_ascii_ignored_file_the_result_would_overwrite_is_refused() {
    let w = world();
    exclude(&w, "ö.env");
    write(&w.work, "ö.env", "LOCAL\n");
    main_adds(&w, |d| write(d, "ö.env", "STAND\n"));
    refused_and_intact(&w, "non-ascii", "ö.env", "LOCAL\n");
}

#[test]
fn an_ignored_file_is_not_destroyed_when_the_result_needs_a_directory_there() {
    let w = world();
    exclude(&w, "a");
    write(&w.work, "a", "PRECIOUS\n");
    main_adds(&w, |d| {
        std::fs::create_dir_all(d.join("a")).unwrap();
        write(d, "a/b.txt", "STAND\n");
    });
    refused_and_intact(&w, "file vs dir", "a", "PRECIOUS\n");
}

#[test]
fn an_ignored_directory_is_not_destroyed_when_the_result_needs_a_file_there() {
    let w = world();
    exclude(&w, "a/");
    std::fs::create_dir_all(w.work.join("a")).unwrap();
    write(&w.work, "a/x.txt", "PRECIOUS\n");
    main_adds(&w, |d| write(d, "a", "STAND\n"));
    refused_and_intact(&w, "dir vs file", "a/x.txt", "PRECIOUS\n");
}

#[test]
fn a_reverted_commit_is_not_labelled_proven() {
    let w = world();
    commit(&w.work, "feat.txt", "feature\n", "feat");
    git(&w.seed, &["checkout", "-q", "main"]);
    commit(&w.seed, "feat.txt", "feature\n", "feat landed");
    git(&w.seed, &["revert", "--no-edit", "HEAD"]);
    git(&w.seed, &["push", "-q", "origin", "main"]);
    diverge_remote(&w, "r.txt", "r\n", "remote only");
    let (_, j) = json(&w.work, &[]);
    assert_eq!(j["proven"], false, "{j}");
    let text = String::from_utf8_lossy(&cake(&w.work, &[]).stdout).to_string();
    assert!(!text.contains("proven: every"), "{text}");
}

#[test]
fn a_branch_named_backup_gives_a_clean_refusal() {
    let w = world();
    w.main_moves(false);
    git(&w.work, &["branch", "backup", "origin/main"]);
    let before = w.refs();
    let o = cake(&w.work, &["--apply"]);
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stdout).contains("blocks the backup branch"));
    assert_eq!(w.refs(), before);
}

#[test]
fn patch_ids_see_bytes_that_are_not_utf8() {
    let w = world();
    std::fs::write(w.seed.join("l1.txt"), b"caf\n").unwrap();
    git(&w.seed, &["add", "l1.txt"]);
    git(&w.seed, &["commit", "-q", "-m", "l1"]);
    git(&w.seed, &["push", "-q", "origin", "wip/bob"]);
    git(&w.work, &["pull", "-q", "--ff-only"]);
    std::fs::write(w.work.join("l1.txt"), b"caf\xe9 LOCAL\n").unwrap();
    git(&w.work, &["commit", "-q", "-am", "accent"]);
    std::fs::write(w.seed.join("l1.txt"), b"caf\xe8 LOCAL\n").unwrap();
    git(&w.seed, &["commit", "-q", "-am", "other accent"]);
    git(&w.seed, &["push", "-q", "origin", "wip/bob"]);
    w.fetch();
    let (_, j) = json(&w.work, &[]);
    assert_eq!(classes(&j), ["unmatched"], "{j}");
}

// ---- cake stand --flatten: the stand plus ONE commit, the three-way merge of the wips and the stand

const SIDE: &str = "stand/wip-bob";

fn heads(w: &W) -> String {
    // every local branch except the side ref
    w.refs()
        .lines()
        .filter(|l| !l.contains("refs/heads/stand/"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn flatten_a_clean_wip_is_one_commit_whose_tree_is_the_merge() {
    let w = world();
    w.main_moves(false);
    let old = git(&w.work, &["rev-parse", "HEAD"]);
    let (ok, j) = json(&w.work, &["--flatten"]);
    assert!(ok, "{j}");
    assert_eq!(j["rebase"]["flatten"]["folded"], 2);
    assert_eq!(j["rebase"]["tree_matches"], true);
    assert_eq!(
        git(&w.work, &["rev-parse", "HEAD"]),
        old,
        "a dry run moves nothing"
    );
    let (ok, j) = json(&w.work, &["--flatten", "--apply"]);
    assert!(ok, "{j}");
    let a = &j["applied"];
    assert_eq!(
        git(&w.work, &["rev-list", "--count", "origin/main..wip/bob"]),
        "1"
    );
    assert_eq!(
        git(&w.work, &["rev-parse", a["backup"].as_str().unwrap()]),
        old
    );
    let merged = git(
        &w.work,
        &["merge-tree", "--write-tree", &old, "origin/main"],
    );
    assert_eq!(git(&w.work, &["rev-parse", "HEAD^{tree}"]), merged);
    let msg = git(&w.work, &["log", "-1", "--format=%B"]);
    assert!(msg.contains(&format!("Cake-Stand-Source: {old}")), "{msg}");
    assert!(
        msg.contains("- wip: a") && msg.contains("- wip: b"),
        "{msg}"
    );
    assert_eq!(
        git(&w.work, &["log", "-1", "--format=%an %aI"]),
        git(&w.work, &["log", "-1", "--format=%an %aI", &old])
    );
    assert_eq!(git(&w.work, &["status", "--porcelain"]), "");
    assert!(
        a["not_done"][0]
            .as_str()
            .unwrap()
            .starts_with("git push --force-with-lease=wip/bob:")
    );
}

#[test]
fn flatten_twice_is_a_no_op() {
    let w = world();
    w.main_moves(false);
    let (ok, _) = json(&w.work, &["--flatten", "--apply"]);
    assert!(ok);
    let before = w.refs();
    let (ok, j) = json(&w.work, &["--flatten", "--apply"]);
    assert!(ok, "{j}");
    assert_eq!(j["rebase"]["noop"], true);
    assert_eq!(w.refs(), before);
}

/// main edits b.txt; the wip merges main with a hand-made resolution; then main moves again.
fn merged_with_resolution(w: &W) {
    git(&w.seed, &["checkout", "-q", "main"]);
    commit(&w.seed, "b.txt", "b\nmain b\n", "main: b");
    git(&w.seed, &["push", "-q", "origin", "main"]);
    git(&w.seed, &["checkout", "-q", "wip/bob"]);
    let m = Command::new("git")
        .arg("-C")
        .arg(&w.seed)
        .args(["merge", "--no-edit", "origin/main"])
        .envs(ENV)
        .output()
        .unwrap();
    assert!(!m.status.success(), "the merge must conflict");
    write(&w.seed, "b.txt", "b\nwip b\nmain b\n");
    git(&w.seed, &["add", "b.txt"]);
    git(&w.seed, &["commit", "-q", "--no-edit"]);
    git(&w.seed, &["push", "-q", "origin", "wip/bob"]);
    git(&w.work, &["pull", "-q", "--ff-only"]);
    w.main_moves(false);
}

#[test]
fn flatten_keeps_a_merge_resolution_a_rebase_throws_away() {
    let w = world();
    merged_with_resolution(&w);
    let (ok, j) = json(&w.work, &[]);
    assert!(!ok);
    assert!(!j["rebase"]["conflicts"].as_array().unwrap().is_empty());
    let (ok, j) = json(&w.work, &["--flatten", "--apply"]);
    assert!(ok, "{j}");
    assert_eq!(j["rebase"]["conflicts"].as_array().unwrap().len(), 0);
    assert_eq!(git(&w.work, &["show", "wip/bob:b.txt"]), "b\nwip b\nmain b");
    assert!(w.work.join("d.txt").exists());
}

/// main edits the line the wip's `wip: a` edits, and the wip never merged it: a real decision.
fn real_conflict(w: &W) {
    git(&w.seed, &["checkout", "-q", "main"]);
    commit(&w.seed, "a.txt", "a\nMAIN a\n", "main: a");
    git(&w.seed, &["push", "-q", "origin", "main"]);
    w.fetch();
}

/// Check the side ref out, run `f` there, commit with `msg`.
fn on_side(w: &W, msg: &str, f: impl FnOnce(&Path)) {
    let dir = w._t.path().join("side-wt");
    let _ = std::fs::remove_dir_all(&dir);
    git(
        &w.work,
        &["worktree", "add", "-q", dir.to_str().unwrap(), SIDE],
    );
    f(&dir);
    git(&dir, &["add", "-A"]);
    git(&dir, &["commit", "-q", "--allow-empty", "-m", msg]);
    git(
        &w.work,
        &["worktree", "remove", "--force", dir.to_str().unwrap()],
    );
}

fn resolve(w: &W) -> (bool, Value) {
    json(&w.work, &["--flatten", "--resolve", SIDE, "--apply"])
}

#[test]
fn flatten_carries_a_real_conflict_to_a_side_ref_with_a_decision_list() {
    let w = world();
    real_conflict(&w);
    let before = heads(&w);
    let (ok, j) = json(&w.work, &["--flatten", "--apply"]);
    assert!(!ok, "decisions remain: nonzero");
    assert_eq!(j["side_ref"], SIDE);
    assert!(j["applied"].is_null());
    let c = &j["rebase"]["conflicts"][0];
    assert_eq!(c["files"][0], "a.txt");
    assert_eq!(c["sides"][0]["kind"], "content");
    assert!(c["sides"][0]["base"].is_string() && c["sides"][0]["wip"].is_string());
    assert_eq!(
        heads(&w),
        before,
        "the wip and every other branch are untouched"
    );
    assert_eq!(git(&w.work, &["branch", "--list", "backup/*"]), "");
    let text = String::from_utf8_lossy(&cake(&w.work, &["--flatten"]).stdout).to_string();
    assert!(
        text.contains("DECISION needed")
            && text.contains("Cake-Resolved: a.txt = wip|stand|merged|deleted"),
        "{text}"
    );
    // the side ref is the one live ref of the wip, listed under its own heading
    let (_, j2) = json(&w.work, &["--flatten"]);
    assert_eq!(j2["live_side_ref"], SIDE);
    assert_eq!(j2["unpushed_elsewhere"].as_array().unwrap().len(), 0);
    // running it again reuses it
    let (_, j3) = json(&w.work, &["--flatten", "--apply"]);
    assert_eq!(j3["side_ref"], SIDE);
    assert_eq!(
        git(&w.work, &["branch", "--list", "stand/*"])
            .lines()
            .count(),
        1
    );
}

/// `file` is `base` on main and in the wip's history; then the wip makes it `wip` and main `main`.
fn both_write(w: &W, file: &str, base: &str, wip: &str, main: &str) {
    git(&w.seed, &["checkout", "-q", "main"]);
    if let Some(d) = Path::new(file).parent() {
        std::fs::create_dir_all(w.seed.join(d)).unwrap();
    }
    commit(&w.seed, file, base, "main: the file");
    git(&w.seed, &["checkout", "-q", "wip/bob"]);
    git(&w.seed, &["merge", "-q", "--no-edit", "main"]);
    commit(&w.seed, file, wip, "wip: the file");
    git(&w.seed, &["checkout", "-q", "main"]);
    commit(&w.seed, file, main, "main: the file again");
    git(&w.seed, &["push", "-q", "origin", "main", "wip/bob"]);
    git(&w.work, &["pull", "-q", "--ff-only"]);
    w.fetch();
}

const R1: &str = "{\"n\":1}\n";

#[test]
fn records_both_sides_appended_are_all_kept_by_a_flatten() {
    let w = world();
    let (wip, main) = (format!("{R1}{{\"n\":2}}\n"), format!("{R1}{{\"n\":3}}\n"));
    both_write(&w, "sub/.qual", R1, &wip, &main);
    let before = w.refs();
    let (ok, j) = json(&w.work, &["--flatten"]);
    assert!(ok, "the prediction is clean: {j}");
    assert_eq!(j["rebase"]["conflicts"].as_array().unwrap().len(), 0);
    assert_eq!(j["rebase"]["flatten"]["kept_both"][0], "sub/.qual");
    assert_eq!(w.refs(), before);
    let predicted = j["rebase"]["predicted_tree"].as_str().unwrap().to_string();
    let (ok, j) = json(&w.work, &["--flatten", "--apply"]);
    assert!(ok, "{j}");
    assert_eq!(j["rebase"]["tree_matches"], true);
    assert_eq!(git(&w.work, &["rev-parse", "HEAD^{tree}"]), predicted);
    assert_eq!(
        std::fs::read_to_string(w.work.join("sub/.qual")).unwrap(),
        format!("{R1}{{\"n\":3}}\n{{\"n\":2}}\n")
    );
    assert_eq!(git(&w.work, &["show", "HEAD:a.txt"]), "a\nwip a");
    assert_eq!(git(&w.work, &["status", "--porcelain"]), "");
    let (ok, j) = json(&w.work, &["--flatten", "--apply"]);
    assert!(ok, "{j}");
    assert_eq!(j["rebase"]["noop"], true);
}

/// Under `merge=union` git keeps both sides' lines, so a record that landed and is still on the wip
/// came out twice. It is there once, where the stand has it, and nothing else is dropped: not a
/// record that differs by one space, not a line that is no record, not what one side wrote twice.
#[test]
fn a_landed_record_the_union_merge_doubled_is_there_once() {
    let line = |n: &str| format!("{{\"n\":{n}}}\n");
    let (landed, near) = (line("5"), line(" 5"));
    for file in [".qual", "sub/x.rs.qual"] {
        let w = world();
        git(&w.seed, &["checkout", "-q", "main"]);
        commit(&w.seed, ".gitattributes", "*.qual merge=union\n", "union for qual");
        let twice = line("8").repeat(2);
        let wip = format!("{R1}{}{twice}{near}note\n{landed}{}", line("2"), line("6"));
        let main = format!("{R1}{}note\n{landed}{}", line("3"), line("4"));
        both_write(&w, file, R1, &wip, &main);
        let (ok, j) = json(&w.work, &["--flatten", "--apply"]);
        assert!(ok, "{j}");
        let got = std::fs::read_to_string(w.work.join(file)).unwrap();
        let n = |l: &str| got.lines().filter(|x| *x == l.trim_end()).count();
        assert_eq!(n(&landed), 1, "{got}");
        assert_eq!(n("note"), 2, "not a record, so it is git's merge: {got}");
        assert_eq!(n(&line("8")), 2, "the wip's own: {got}");
        for l in [R1, &line("2"), &line("3"), &line("4"), &line("6"), &near] {
            assert_eq!(n(l), 1, "{l}: {got}");
        }
        assert!(got.ends_with(&format!("{landed}{}", line("4"))), "the stand's copy stays: {got}");
        assert_eq!(j["rebase"]["flatten"]["kept_both"][0], file);
        let (ok, j) = json(&w.work, &["--flatten", "--apply"]);
        assert!(ok, "{j}");
        assert_eq!(j["rebase"]["noop"], true);
    }
}

#[test]
fn a_records_conflict_that_is_not_only_appends_stays_a_conflict() {
    let two = format!("{R1}{{\"n\":2}}\n");
    let three = format!("{R1}{{\"n\":3}}\n");
    for (why, file, wip, main) in [
        ("the wip removed a record", ".qual", "{\"n\":2}\n", three.as_str()),
        ("main removed a record", ".qual", two.as_str(), "{\"n\":3}\n"),
        ("not JSON", ".qual", "{\"n\":1}\nnot json\n", three.as_str()),
        ("another name", "x.qual", two.as_str(), three.as_str()),
    ] {
        let w = world();
        both_write(&w, file, R1, wip, main);
        let before = heads(&w);
        let (ok, j) = json(&w.work, &["--flatten", "--apply"]);
        assert!(!ok, "{why}: {j}");
        assert_eq!(j["rebase"]["conflicts"][0]["files"][0], file, "{why}");
        assert!(j["applied"].is_null(), "{why}");
        assert_eq!(heads(&w), before, "{why}");
    }
}

#[test]
fn settled_records_are_not_asked_about_beside_a_real_conflict() {
    let w = world();
    let (wip, main) = (format!("{R1}{{\"n\":2}}\n"), format!("{R1}{{\"n\":3}}\n"));
    both_write(&w, ".qual", R1, &wip, &main);
    real_conflict(&w);
    let (ok, j) = json(&w.work, &["--flatten", "--apply"]);
    assert!(!ok, "{j}");
    let files = j["rebase"]["conflicts"][0]["files"].as_array().unwrap();
    assert_eq!(files, &[Value::from("a.txt")]);
    on_side(&w, "decided\n\nCake-Resolved: a.txt = wip", |d| {
        write(d, "a.txt", "a\nwip a\n")
    });
    let (ok, j) = resolve(&w);
    assert!(ok, "{j}");
    assert_eq!(
        std::fs::read_to_string(w.work.join(".qual")).unwrap(),
        format!("{R1}{{\"n\":3}}\n{{\"n\":2}}\n")
    );
}

#[test]
fn an_untouched_side_ref_is_not_a_resolution() {
    // modify/delete: the side ref holds the stand's file with no conflict markers in it
    let w = world();
    git(&w.seed, &["checkout", "-q", "wip/bob"]);
    git(&w.seed, &["rm", "-q", "a.txt"]);
    git(&w.seed, &["commit", "-q", "-m", "wip removes a"]);
    git(&w.seed, &["push", "-q", "origin", "wip/bob"]);
    git(&w.work, &["pull", "-q", "--ff-only"]);
    real_conflict(&w);
    let (ok, j) = json(&w.work, &["--flatten", "--apply"]);
    assert!(!ok);
    assert_eq!(
        j["rebase"]["conflicts"][0]["sides"][0]["kind"],
        "modify/delete"
    );
    let before = heads(&w);
    let (ok, j) = resolve(&w);
    assert!(!ok);
    let r = j["refusals"][0].as_str().unwrap();
    assert!(
        r.contains("undecided") && r.contains("Cake-Resolved: a.txt = wip|stand|merged|deleted"),
        "{r}"
    );
    assert_eq!(heads(&w), before);
    // an honest claim moves the wip
    on_side(&w, "resolved\n\nCake-Resolved: a.txt = deleted", |d| {
        std::fs::remove_file(d.join("a.txt")).unwrap();
    });
    let (ok, j) = resolve(&w);
    assert!(ok, "{j}");
    assert!(
        git(&w.work, &["ls-tree", "--name-only", "wip/bob"])
            .lines()
            .all(|l| l != "a.txt")
    );
    // a claim the tree does not back is refused
}

#[test]
fn a_claim_the_tree_does_not_back_is_refused() {
    let w = world();
    real_conflict(&w);
    let (ok, _) = json(&w.work, &["--flatten", "--apply"]);
    assert!(!ok);
    // says `stand`, but the tree holds the conflicted text
    on_side(&w, "resolved\n\nCake-Resolved: a.txt = stand", |d| {
        write(d, "a.txt", "something else\n")
    });
    let before = heads(&w);
    let (ok, j) = resolve(&w);
    assert!(!ok);
    assert!(
        j["refusals"][0]
            .as_str()
            .unwrap()
            .contains("the claim `stand` does not hold"),
        "{j}"
    );
    assert_eq!(heads(&w), before);
    // markers behind a `merged` claim are refused too
    on_side(&w, "again\n\nCake-Resolved: a.txt = merged", |d| {
        write(d, "a.txt", "a\n<<<<<<< x\nA\n=======\nB\n>>>>>>> y\n")
    });
    let (ok, j) = resolve(&w);
    assert!(!ok);
    assert!(j["refusals"][0].as_str().unwrap().contains("a.txt"), "{j}");
    assert_eq!(heads(&w), before);
}

#[test]
fn resolve_moves_the_wip_and_keeps_the_backup() {
    let w = world();
    real_conflict(&w);
    let old = git(&w.work, &["rev-parse", "wip/bob"]);
    let (ok, _) = json(&w.work, &["--flatten", "--apply"]);
    assert!(!ok);
    on_side(&w, "resolved\n\nCake-Resolved: a.txt = merged", |d| {
        write(d, "a.txt", "a\nMAIN a\nwip a\n")
    });
    let (ok, j) = resolve(&w);
    assert!(ok, "{j}");
    let a = &j["applied"];
    assert_eq!(
        git(&w.work, &["rev-parse", a["backup"].as_str().unwrap()]),
        old
    );
    assert_eq!(
        git(&w.work, &["rev-list", "--count", "origin/main..wip/bob"]),
        "1"
    );
    assert_eq!(git(&w.work, &["show", "wip/bob:a.txt"]), "a\nMAIN a\nwip a");
    assert_eq!(git(&w.work, &["show", "wip/bob:b.txt"]), "b\nwip b");
    assert!(
        a["not_done"][0]
            .as_str()
            .unwrap()
            .contains("--force-with-lease=wip/bob:")
    );
    assert!(
        git(&w.work, &["branch", "--list", SIDE]).contains(SIDE),
        "nothing deleted"
    );
    // a second flatten before the push is a no-op (compared with the new local wip)
    let before = w.refs();
    let (ok, j) = json(&w.work, &["--flatten", "--apply"]);
    assert!(ok, "{j}");
    assert_eq!(j["rebase"]["noop"], true, "{j}");
    assert_eq!(w.refs(), before);
}

#[test]
fn resolve_refuses_a_change_outside_the_conflicted_files() {
    let w = world();
    real_conflict(&w);
    let (ok, _) = json(&w.work, &["--flatten", "--apply"]);
    assert!(!ok);
    on_side(&w, "resolved\n\nCake-Resolved: a.txt = merged", |d| {
        write(d, "a.txt", "a\nresolved\n");
        write(d, "c.txt", "tampered\n");
    });
    let before = heads(&w);
    let (ok, j) = resolve(&w);
    assert!(!ok);
    assert!(
        j["refusals"].to_string().contains("not conflicted: c.txt"),
        "{j}"
    );
    assert_eq!(heads(&w), before);
}

#[test]
fn an_amended_or_forged_side_commit_is_refused() {
    let w = world();
    real_conflict(&w);
    let (ok, _) = json(&w.work, &["--flatten", "--apply"]);
    assert!(!ok);
    let before = heads(&w);
    // amend the commit cake wrote (its trailers stay), claim and all
    let dir = w._t.path().join("side-wt");
    git(
        &w.work,
        &["worktree", "add", "-q", dir.to_str().unwrap(), SIDE],
    );
    write(&dir, "a.txt", "a\nBOTH\n");
    write(&dir, "w1x.txt", "evil\n");
    git(&dir, &["add", "-A"]);
    let m = git(&dir, &["log", "-1", "--format=%B"]);
    git(
        &dir,
        &[
            "commit",
            "-q",
            "--amend",
            "-m",
            &format!("{m}\nCake-Resolved: a.txt = merged"),
        ],
    );
    git(
        &w.work,
        &["worktree", "remove", "--force", dir.to_str().unwrap()],
    );
    let (ok, j) = resolve(&w);
    assert!(!ok);
    assert!(
        j["refusals"].to_string().contains("amended or replaced"),
        "{j}"
    );
    assert_eq!(heads(&w), before);
    // a branch made by hand, with forged trailers, was never written by cake
    git(&w.work, &["branch", "stand/forged", "origin/main"]);
    let (ok, j) = json(
        &w.work,
        &["--flatten", "--resolve", "stand/forged", "--apply"],
    );
    assert!(!ok);
    assert!(
        j["refusals"].to_string().contains("was not written by"),
        "{j}"
    );
}

#[test]
fn non_ascii_paths_resolve() {
    let w = world();
    git(&w.seed, &["checkout", "-q", "wip/bob"]);
    commit(&w.seed, "ä.txt", "a\nWIP\n", "wip adds ä");
    git(&w.seed, &["push", "-q", "origin", "wip/bob"]);
    git(&w.work, &["pull", "-q", "--ff-only"]);
    git(&w.seed, &["checkout", "-q", "main"]);
    commit(&w.seed, "ä.txt", "a\nSTAND\n", "main adds ä");
    git(&w.seed, &["push", "-q", "origin", "main"]);
    w.fetch();
    let (ok, j) = json(&w.work, &["--flatten", "--apply"]);
    assert!(!ok);
    assert_eq!(j["rebase"]["conflicts"][0]["files"][0], "ä.txt");
    on_side(&w, "resolved\n\nCake-Resolved: ä.txt = merged", |d| {
        write(d, "ä.txt", "a\nBOTH\n")
    });
    let (ok, j) = resolve(&w);
    assert!(ok, "{j}");
    assert_eq!(git(&w.work, &["show", "wip/bob:ä.txt"]), "a\nBOTH");
}

#[test]
fn flatten_carries_both_wips_when_they_diverged() {
    let w = world();
    // local deletes c.txt (a deletion), remote adds r.txt: neither side may be dropped
    git(&w.work, &["rm", "-q", "c.txt"]);
    git(&w.work, &["commit", "-q", "-m", "local removes c"]);
    diverge_remote(&w, "r.txt", "r\n", "remote adds r");
    w.main_moves(false);
    let local = git(&w.work, &["rev-parse", "wip/bob"]);
    let remote = git(&w.work, &["rev-parse", "origin/wip/bob"]);
    let (ok, j) = json(&w.work, &["--flatten", "--apply"]);
    assert!(ok, "{j}");
    let tree = git(&w.work, &["ls-tree", "--name-only", "wip/bob"]);
    assert!(tree.lines().any(|l| l == "r.txt"), "{tree}");
    assert!(
        tree.lines().all(|l| l != "c.txt"),
        "the local deletion is carried: {tree}"
    );
    let a = &j["applied"];
    assert_eq!(
        git(&w.work, &["rev-parse", a["backup"].as_str().unwrap()]),
        local
    );
    assert_eq!(
        git(
            &w.work,
            &["rev-parse", a["backup_remote"].as_str().unwrap()]
        ),
        remote
    );
    // the mirror: a deletion on the remote side is carried too
    let w = world();
    commit(&w.work, "l.txt", "l\n", "local adds l");
    git(&w.seed, &["checkout", "-q", "wip/bob"]);
    git(&w.seed, &["rm", "-q", "c.txt"]);
    git(&w.seed, &["commit", "-q", "-m", "remote removes c"]);
    git(&w.seed, &["push", "-q", "origin", "wip/bob"]);
    w.main_moves(false);
    let (ok, j) = json(&w.work, &["--flatten", "--apply"]);
    assert!(ok, "{j}");
    let tree = git(&w.work, &["ls-tree", "--name-only", "wip/bob"]);
    assert!(
        tree.lines().any(|l| l == "l.txt") && tree.lines().all(|l| l != "c.txt"),
        "{tree}"
    );
}

#[test]
fn two_wips_that_disagree_are_a_wip_vs_wip_decision_and_from_only_labels() {
    let w = world();
    commit(&w.work, "c.txt", "LOCAL\n", "local edits c");
    diverge_remote(&w, "c.txt", "REMOTE\n", "remote edits c");
    w.main_moves(false);
    let (ok, j) = json(&w.work, &["--flatten", "--from", "local"]);
    assert!(!ok);
    let s = &j["rebase"]["conflicts"][0]["sides"][0];
    assert_eq!(s["kind"], "wip-vs-wip");
    assert_eq!(s["path"], "c.txt");
    assert_eq!(s["preferred"], "local");
    let text = String::from_utf8_lossy(&cake(&w.work, &["--flatten"]).stdout).to_string();
    assert!(
        text.contains("Cake-Resolved: c.txt = local|remote|merged|deleted"),
        "{text}"
    );
    // nothing was chosen for him: --apply still only writes the side ref
    let before = heads(&w);
    let (ok, j) = json(&w.work, &["--flatten", "--from", "local", "--apply"]);
    assert!(!ok);
    assert_eq!(j["side_ref"], SIDE);
    assert_eq!(heads(&w), before);
    // choosing `local` is a claim the tree must back
    on_side(&w, "resolved\n\nCake-Resolved: c.txt = local", |d| {
        write(d, "c.txt", "LOCAL\n")
    });
    let (ok, j) = resolve(&w);
    assert!(ok, "{j}");
    assert_eq!(git(&w.work, &["show", "wip/bob:c.txt"]), "LOCAL");
}

#[test]
fn from_is_validated() {
    let w = world();
    for a in [
        vec!["--flatten", "--from", "bogus"],
        vec!["--from", "local"],
    ] {
        let o = cake(&w.work, &a);
        assert!(!o.status.success(), "{a:?}");
        assert!(
            String::from_utf8_lossy(&o.stderr).contains("--from"),
            "{a:?}"
        );
    }
}

#[test]
fn a_plan_that_cuts_by_commit_refuses_flatten() {
    let w = world();
    w.main_moves(false);
    std::fs::create_dir_all(w.work.join("cake/slice")).unwrap();
    write(
        &w.work,
        "cake/slice/pr.toml",
        "[meta]\nbase = 'main'\n\n[[slice]]\nid = 'one'\ncommit = 'abc'\ntake = []\n",
    );
    git(&w.work, &["add", "-A"]);
    git(&w.work, &["commit", "-q", "-m", "plan"]);
    let before = w.refs();
    let o = cake(&w.work, &["--flatten", "--apply"]);
    assert!(!o.status.success());
    let text = String::from_utf8_lossy(&o.stdout).to_string();
    assert!(
        text.contains("cuts slices by commit") && text.contains("cake/slice/pr.toml:6"),
        "{text}"
    );
    assert_eq!(w.refs(), before);
}

// ---- third review of cake#111

/// `file` (five lines) is on main and merged into the wip; then: local edits line 2, the remote
/// wip edits line 2 differently, and the stand does `stand` to it.
fn tri_with(file: &str, stand: impl FnOnce(&Path)) -> W {
    let w = world();
    git(&w.seed, &["checkout", "-q", "main"]);
    if let Some((d, _)) = file.rsplit_once('/') {
        std::fs::create_dir_all(w.seed.join(d)).unwrap();
    }
    commit(&w.seed, file, "a\nb\nc\nd\ne\n", "main adds it");
    git(&w.seed, &["push", "-q", "origin", "main"]);
    git(&w.seed, &["checkout", "-q", "wip/bob"]);
    git(&w.seed, &["merge", "-q", "--no-edit", "origin/main"]);
    git(&w.seed, &["push", "-q", "origin", "wip/bob"]);
    git(&w.work, &["pull", "-q", "--ff-only"]);
    commit(&w.work, file, "a\nLOCAL\nc\nd\ne\n", "local edit");
    diverge_remote(&w, file, "a\nREMOTE\nc\nd\ne\n", "remote edit");
    git(&w.seed, &["checkout", "-q", "main"]);
    stand(&w.seed);
    git(&w.seed, &["add", "-A"]);
    git(&w.seed, &["commit", "-q", "-m", "main moves it"]);
    git(&w.seed, &["push", "-q", "origin", "main"]);
    w.fetch();
    w
}

fn tri(stand_line: usize) -> W {
    tri_with("f.txt", |d| {
        let t = if stand_line == 5 {
            "a\nb\nc\nd\nSTAND-E\n"
        } else {
            "a\nSTAND\nc\nd\ne\n"
        };
        write(d, "f.txt", t)
    })
}

#[test]
fn the_two_wips_are_decided_first_and_a_local_claim_keeps_the_stands_change() {
    let w = tri(5);
    let (ok, j) = json(&w.work, &["--flatten", "--apply"]);
    assert!(!ok);
    assert_eq!(
        j["rebase"]["flatten"]["stage"], 1,
        "the report says which stage: {j}"
    );
    let s = &j["rebase"]["conflicts"][0]["sides"][0];
    assert_eq!(s["kind"], "wip-vs-wip");
    // the side ref holds only the merge of the two wips: the stand's line 5 is not in it yet
    assert!(!git(&w.work, &["show", &format!("{SIDE}:f.txt")]).contains("STAND-E"));
    // markers left behind a `merged` claim are refused
    on_side(&w, "x\n\nCake-Resolved: f.txt = merged", |_| {});
    let before = heads(&w);
    let (ok, j) = resolve(&w);
    assert!(!ok);
    assert!(j["refusals"].to_string().contains("f.txt"), "{j}");
    assert_eq!(heads(&w), before);
    // the local file, as it is: stage 1 is decided, and the merge with the stand follows
    let local = git(&w.work, &["show", "wip/bob:f.txt"]);
    on_side(&w, "y\n\nCake-Resolved: f.txt = local", |d| {
        write(d, "f.txt", &format!("{local}\n"))
    });
    let (ok, j) = resolve(&w);
    assert!(ok, "{j}");
    let body = git(&w.work, &["show", "wip/bob:f.txt"]);
    assert!(body.contains("LOCAL") && body.contains("STAND-E"), "{body}");
    assert_eq!(
        git(&w.work, &["rev-list", "--count", "origin/main..wip/bob"]),
        "1"
    );
}

#[test]
fn when_all_three_disagree_stage_two_asks_about_the_stand() {
    let w = tri(2);
    let (ok, j) = json(&w.work, &["--flatten", "--apply"]);
    assert!(!ok);
    assert_eq!(j["rebase"]["flatten"]["stage"], 1);
    let local = git(&w.work, &["show", "wip/bob:f.txt"]);
    on_side(&w, "x\n\nCake-Resolved: f.txt = local", |d| {
        write(d, "f.txt", &format!("{local}\n"))
    });
    let (ok, j) = resolve(&w);
    assert!(!ok, "the merge with the stand conflicts: {j}");
    assert_eq!(j["rebase"]["flatten"]["stage"], 2);
    assert_eq!(j["side_ref"], SIDE);
    assert_eq!(j["rebase"]["conflicts"][0]["sides"][0]["kind"], "content");
    assert!(git(&w.work, &["branch", "--list", "stand/*stage1*"]).contains("stage1"));
    on_side(&w, "y\n\nCake-Resolved: f.txt = merged", |d| {
        write(d, "f.txt", "a\nLOCAL+STAND\nc\nd\ne\n")
    });
    let (ok, j) = resolve(&w);
    assert!(ok, "{j}");
    assert_eq!(
        git(&w.work, &["show", "wip/bob:f.txt"]),
        "a\nLOCAL+STAND\nc\nd\ne"
    );
}

fn no_markers_and_no_old_path(w: &W, old: &str, new: &str) {
    let tree = git(&w.work, &["ls-tree", "-r", "--name-only", "wip/bob"]);
    assert!(tree.lines().any(|l| l == new), "{new} in {tree}");
    assert!(tree.lines().all(|l| l != old), "{old} is gone: {tree}");
    let body = git(&w.work, &["show", &format!("wip/bob:{new}")]);
    assert!(
        !body.contains("<<<<<<<") && !body.contains(">>>>>>>"),
        "{body}"
    );
    assert!(body.contains("LOCAL") && body.contains("STAND-E"), "{body}");
}

#[test]
fn a_file_the_stand_renamed_is_decided_where_the_wips_disagree_and_lands_at_its_new_path() {
    let w = tri_with("f.txt", |d| {
        git(d, &["mv", "f.txt", "g.txt"]);
        write(d, "g.txt", "a\nb\nc\nd\nSTAND-E\n");
    });
    let (ok, j) = json(&w.work, &["--flatten", "--apply"]);
    assert!(!ok);
    assert_eq!(j["rebase"]["conflicts"][0]["sides"][0]["path"], "f.txt");
    let local = git(&w.work, &["show", "wip/bob:f.txt"]);
    on_side(&w, "x\n\nCake-Resolved: f.txt = local", |d| {
        write(d, "f.txt", &format!("{local}\n"))
    });
    let (ok, j) = resolve(&w);
    assert!(ok, "{j}");
    no_markers_and_no_old_path(&w, "f.txt", "g.txt");
}

#[test]
fn a_directory_the_stand_renamed_is_followed_too() {
    let w = tri_with("d/x.txt", |d| {
        git(d, &["mv", "d", "e"]);
        write(d, "e/x.txt", "a\nb\nc\nd\nSTAND-E\n");
    });
    let (ok, j) = json(&w.work, &["--flatten", "--apply"]);
    assert!(!ok);
    assert_eq!(j["rebase"]["conflicts"][0]["sides"][0]["path"], "d/x.txt");
    let local = git(&w.work, &["show", "wip/bob:d/x.txt"]);
    on_side(&w, "x\n\nCake-Resolved: d/x.txt = local", |d| {
        write(d, "d/x.txt", &format!("{local}\n"))
    });
    let (ok, j) = resolve(&w);
    assert!(ok, "{j}");
    no_markers_and_no_old_path(&w, "d/x.txt", "e/x.txt");
}

#[test]
fn the_backstop_refuses_a_result_that_adds_conflict_markers() {
    let w = world();
    commit(
        &w.work,
        "t.txt",
        "<<<<<<< x\nA\n=======\nB\n>>>>>>> y\n",
        "wip with markers",
    );
    w.main_moves(false);
    let before = w.refs();
    for a in [vec!["--flatten", "--apply"], vec!["--apply"]] {
        let o = cake(&w.work, &a);
        assert!(!o.status.success(), "{a:?}");
        let text = String::from_utf8_lossy(&o.stdout).to_string();
        assert!(
            text.contains("conflict markers that the stand does not have")
                && text.contains("t.txt"),
            "{a:?}: {text}"
        );
    }
    assert_eq!(w.refs(), before);
}

#[test]
fn a_second_apply_at_the_same_tip_reuses_the_backup() {
    let w = world();
    w.main_moves(false);
    let old = git(&w.work, &["rev-parse", "wip/bob"]);
    let (ok, j) = json(&w.work, &["--flatten", "--apply"]);
    assert!(ok, "{j}");
    // put the old tip back (a lost race, or a retry) and apply again
    git(&w.work, &["reset", "-q", "--hard", &old]);
    let (ok, _) = json(&w.work, &["--flatten", "--apply"]);
    assert!(ok);
    let at_old = git(
        &w.work,
        &[
            "for-each-ref",
            "--points-at",
            &old,
            "--format=%(refname)",
            "refs/heads/backup/",
        ],
    );
    assert_eq!(at_old.lines().count(), 1, "{at_old}");
}

#[test]
fn restack_with_nothing_moved_adds_no_superseded_ref() {
    let w = world();
    real_conflict(&w);
    let (ok, _) = json(&w.work, &["--flatten", "--apply"]);
    assert!(!ok);
    on_side(&w, "x\n\nCake-Resolved: a.txt = merged", |d| {
        write(d, "a.txt", "a\nBOTH\n")
    });
    let before = w.refs();
    let (_, j) = json(
        &w.work,
        &["--flatten", "--resolve", SIDE, "--restack", "--apply"],
    );
    assert_eq!(j["restacked"]["carried"], serde_json::json!([]));
    assert_eq!(
        git(&w.work, &["branch", "--list", "stand/*superseded*"]),
        ""
    );
    assert_eq!(w.refs(), before);
}

#[test]
fn a_forged_source_trailer_does_not_make_a_wip_look_carried() {
    let w = world();
    diverge_remote(&w, "r.txt", "r\n", "remote adds r");
    let remote = git(&w.work, &["rev-parse", "origin/wip/bob"]);
    // the local commit CLAIMS to be a flatten of the remote tip; it holds none of its content
    write(&w.work, "l.txt", "l\n");
    git(&w.work, &["add", "-A"]);
    git(
        &w.work,
        &[
            "commit",
            "-q",
            "-m",
            "local",
            "-m",
            &format!("Cake-Stand-Source: {remote}"),
        ],
    );
    w.main_moves(false);
    let (ok, j) = json(&w.work, &["--flatten", "--apply"]);
    assert!(ok, "{j}");
    let tree = git(&w.work, &["ls-tree", "--name-only", "wip/bob"]);
    assert!(
        tree.lines().any(|l| l == "r.txt"),
        "the remote's file is carried: {tree}"
    );
    assert!(tree.lines().any(|l| l == "l.txt"));
}

#[test]
fn a_symlink_claim_must_match_the_mode_not_only_the_content() {
    let w = world();
    git(&w.seed, &["checkout", "-q", "main"]);
    git(&w.seed, &["checkout", "-q", "main"]);
    std::os::unix::fs::symlink("a.txt", w.seed.join("lnk")).unwrap();
    git(&w.seed, &["add", "lnk"]);
    git(&w.seed, &["commit", "-q", "-m", "main adds lnk"]);
    git(&w.seed, &["push", "-q", "origin", "main"]);
    git(&w.seed, &["checkout", "-q", "wip/bob"]);
    git(&w.seed, &["merge", "-q", "--no-edit", "origin/main"]);
    std::fs::remove_file(w.seed.join("lnk")).unwrap();
    std::os::unix::fs::symlink("b.txt", w.seed.join("lnk")).unwrap();
    git(&w.seed, &["commit", "-q", "-am", "wip retargets lnk"]);
    git(&w.seed, &["push", "-q", "origin", "wip/bob"]);
    git(&w.work, &["pull", "-q", "--ff-only"]);
    git(&w.seed, &["checkout", "-q", "main"]);
    std::fs::remove_file(w.seed.join("lnk")).unwrap();
    std::os::unix::fs::symlink("c.txt", w.seed.join("lnk")).unwrap();
    git(&w.seed, &["commit", "-q", "-am", "main retargets lnk"]);
    git(&w.seed, &["push", "-q", "origin", "main"]);
    w.fetch();
    let (ok, j) = json(&w.work, &["--flatten", "--apply"]);
    assert!(!ok);
    assert_eq!(j["rebase"]["conflicts"][0]["sides"][0]["kind"], "symlink");
    // a regular file holding the same text has the same blob but not the same type
    on_side(&w, "x\n\nCake-Resolved: lnk = wip", |d| {
        let _ = std::fs::remove_file(d.join("lnk"));
        std::fs::write(d.join("lnk"), "b.txt").unwrap();
    });
    let (ok, j) = resolve(&w);
    assert!(!ok);
    assert!(j["refusals"].to_string().contains("lnk"), "{j}");
    on_side(&w, "y\n\nCake-Resolved: lnk = wip", |d| {
        std::fs::remove_file(d.join("lnk")).unwrap();
        std::os::unix::fs::symlink("b.txt", d.join("lnk")).unwrap();
    });
    let (ok, j) = resolve(&w);
    assert!(ok, "{j}");
    assert_eq!(
        git(&w.work, &["ls-tree", "wip/bob", "lnk"])
            .split(' ')
            .next()
            .unwrap(),
        "120000"
    );
}

#[test]
fn restack_carries_the_decisions_whose_blobs_did_not_change() {
    let w = world();
    // f.txt and g.txt are both on main and merged into the wip; the wip edits both
    git(&w.seed, &["checkout", "-q", "main"]);
    commit(&w.seed, "f.txt", "a\nb\nc\n", "main adds f");
    commit(&w.seed, "g.txt", "a\nb\nc\n", "main adds g");
    git(&w.seed, &["push", "-q", "origin", "main"]);
    git(&w.seed, &["checkout", "-q", "wip/bob"]);
    git(&w.seed, &["merge", "-q", "--no-edit", "origin/main"]);
    write(&w.seed, "f.txt", "a\nWIP\nc\n");
    write(&w.seed, "g.txt", "a\nWIP\nc\n");
    git(&w.seed, &["commit", "-q", "-am", "wip edits f and g"]);
    git(&w.seed, &["push", "-q", "origin", "wip/bob"]);
    git(&w.work, &["pull", "-q", "--ff-only"]);
    // the stand edits f.txt: one decision
    git(&w.seed, &["checkout", "-q", "main"]);
    commit(&w.seed, "f.txt", "a\nSTAND\nc\n", "main edits f");
    git(&w.seed, &["push", "-q", "origin", "main"]);
    w.fetch();
    let (ok, j) = json(&w.work, &["--flatten", "--apply"]);
    assert!(!ok, "{j}");
    assert_eq!(
        j["rebase"]["conflicts"][0]["files"],
        serde_json::json!(["f.txt"])
    );
    on_side(&w, "x\n\nCake-Resolved: f.txt = merged", |d| {
        write(d, "f.txt", "a\nBOTH\nc\n")
    });
    // the stand moves: it now also edits g.txt
    git(&w.seed, &["checkout", "-q", "main"]);
    commit(&w.seed, "g.txt", "a\nSTAND\nc\n", "main edits g");
    git(&w.seed, &["push", "-q", "origin", "main"]);
    w.fetch();
    // without --restack the side ref (which holds work) is not overwritten
    let (ok, j) = json(&w.work, &["--flatten", "--apply"]);
    assert!(!ok);
    assert!(
        j["error"].to_string().contains("older merge")
            || j["refusals"].to_string().contains("older"),
        "{j}"
    );
    let (ok, j) = resolve(&w);
    assert!(!ok, "stale: {j}");
    // with it, the f.txt decision is carried and only g.txt is new
    let (ok, j) = json(
        &w.work,
        &["--flatten", "--resolve", SIDE, "--restack", "--apply"],
    );
    assert!(!ok);
    assert_eq!(
        j["restacked"]["carried"],
        serde_json::json!(["f.txt = merged"]),
        "{j}"
    );
    assert_eq!(
        j["restacked"]["undecided"],
        serde_json::json!(["g.txt"]),
        "{j}"
    );
    assert_eq!(
        git(&w.work, &["show", &format!("{SIDE}:f.txt")]),
        "a\nBOTH\nc"
    );
    assert!(git(&w.work, &["branch", "--list", "stand/*superseded*"]).contains("superseded"));
    on_side(&w, "y\n\nCake-Resolved: g.txt = merged", |d| {
        write(d, "g.txt", "a\nBOTH-G\nc\n")
    });
    let (ok, j) = resolve(&w);
    assert!(ok, "{j}");
    assert_eq!(git(&w.work, &["show", "wip/bob:f.txt"]), "a\nBOTH\nc");
    assert_eq!(git(&w.work, &["show", "wip/bob:g.txt"]), "a\nBOTH-G\nc");
}

#[test]
fn a_conflicted_path_with_a_newline_is_refused_plainly() {
    let w = world();
    git(&w.seed, &["checkout", "-q", "wip/bob"]);
    commit(&w.seed, "nl\nx.txt", "WIP\n", "wip adds nl");
    git(&w.seed, &["push", "-q", "origin", "wip/bob"]);
    git(&w.work, &["pull", "-q", "--ff-only"]);
    git(&w.seed, &["checkout", "-q", "main"]);
    commit(&w.seed, "nl\nx.txt", "STAND\n", "main adds nl");
    git(&w.seed, &["push", "-q", "origin", "main"]);
    w.fetch();
    let before = w.refs();
    let o = cake(&w.work, &["--flatten", "--apply"]);
    assert!(!o.status.success());
    let text = String::from_utf8_lossy(&o.stdout).to_string();
    assert!(
        text.contains("contains a newline") && text.contains("rename that file"),
        "{text}"
    );
    assert_eq!(w.refs(), before, "no side ref was written");
}

#[test]
fn a_wip_that_moves_between_report_and_apply_is_a_plain_refusal_and_loses_nothing() {
    use std::os::unix::fs::PermissionsExt;
    let w = world();
    w.main_moves(false);
    let old = git(&w.work, &["rev-parse", "wip/bob"]);
    let hook = w.work.join(".git/hooks/reference-transaction");
    std::fs::write(
        &hook,
        "#!/bin/sh\n[ \"$1\" = committed ] || exit 0\n[ -n \"$IN_HOOK\" ] && exit 0\nif grep -q refs/heads/backup/; then\n  IN_HOOK=1 git update-ref refs/heads/wip/bob $(IN_HOOK=1 git commit-tree -p refs/heads/wip/bob -m sneaky \"refs/heads/wip/bob^{tree}\")\nfi\n",
    )
    .unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    let o = cake(&w.work, &["--apply"]);
    assert!(!o.status.success());
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(text.contains("changed since the report"), "{text}");
    assert!(text.contains("backup/wip-"), "{text}");
    assert_eq!(
        git(&w.work, &["log", "-1", "--format=%s", "wip/bob"]),
        "sneaky"
    );
    assert_eq!(
        git(&w.work, &["rev-parse", "wip/bob~1"]),
        old,
        "the late commit is kept"
    );
}

/// A stand that was applied asks for a fresh shop snapshot when it ends: it leaves
/// `shop-<owner>.json.want` beside every snapshot in `$XDG_STATE_HOME/cake-serve/ui`, even when a
/// cake started by `cake watch` has another targets file as `$CAKE_TARGETS`. A dry run asks for
/// nothing.
#[test]
fn an_applied_stand_asks_for_a_fresh_shop_snapshot_and_a_dry_run_does_not() {
    let w = world();
    w.main_moves(false);
    let state = tempfile::tempdir().unwrap();
    let ui = state.path().join("cake-serve/ui");
    std::fs::create_dir_all(&ui).unwrap();
    std::fs::write(ui.join("shop-o.json"), "{}").unwrap();
    let elsewhere = state.path().join("watch/targets.toml");
    let run = |a: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_cake"))
            .current_dir(&w.work)
            .arg("stand")
            .args(a)
            .args(["--repo", ".", "--now", "1795953600"])
            .envs(ENV)
            .env("XDG_STATE_HOME", state.path())
            .env("CAKE_TARGETS", &elsewhere)
            .output()
            .unwrap()
    };
    let want = ui.join("shop-o.json.want");
    let o = run(&[]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(!want.exists(), "a dry run asked for a fresh snapshot");
    let o = run(&["--apply"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    // the stand was applied: the wip now stands on the moved main
    assert_eq!(git(&w.work, &["rev-list", "--count", "wip/bob..origin/main"]), "0");
    assert!(want.exists(), "an applied stand left no ask beside the snapshot");
    // only owners with a snapshot are asked for
    assert_eq!(std::fs::read_dir(&ui).unwrap().count(), 2);
}

/// A pull request's branch `pr/x` (not wip/*) off main, with `*.qual merge=union`: the branch and
/// main each add a record to r.qual, so GitHub calls the pull request conflicting. `work` has
/// pr/x checked out.
fn pr_world() -> (W, String) {
    let w = world();
    git(&w.seed, &["checkout", "-q", "main"]);
    commit(&w.seed, ".gitattributes", "*.qual merge=union\n", "union for qual");
    commit(&w.seed, "r.qual", "1\n", "qual");
    git(&w.seed, &["push", "-q", "origin", "main"]);
    git(&w.seed, &["checkout", "-q", "-b", "pr/x"]);
    commit(&w.seed, "r.qual", "1\nx\n", "pr: record x");
    commit(&w.seed, "e.txt", "e\n", "pr: e");
    git(&w.seed, &["push", "-q", "origin", "pr/x"]);
    git(&w.seed, &["checkout", "-q", "main"]);
    commit(&w.seed, "r.qual", "1\nm\n", "main: record m");
    commit(&w.seed, "d.txt", "d\n", "main: d");
    git(&w.seed, &["push", "-q", "origin", "main"]);
    w.fetch();
    git(&w.work, &["checkout", "-q", "-b", "pr/x", "origin/pr/x"]);
    let tip = git(&w.work, &["rev-parse", "pr/x"]);
    (w, tip)
}

/// Not a wip, so it is stood by a merge: the dry run names GitHub's conflict and the union
/// resolution and moves nothing; --apply puts one merge commit on the old tip (kept as it is, so
/// its signatures would be too), with main's records then the branch's, and GitHub's merge of the
/// result and main is clean.
#[test]
fn a_pull_request_branch_is_stood_by_a_merge_that_keeps_its_commits() {
    let (w, tip) = pr_world();
    let before = w.refs();
    let (ok, j) = json(&w.work, &[]);
    assert!(ok, "{j}");
    assert_eq!(j["state"], "merge", "{j}");
    assert_eq!(j["branch"], "pr/x", "{j}");
    assert_eq!(j["kept"], 2, "{j}");
    assert_eq!(j["github_conflicts"], serde_json::json!(["r.qual"]), "{j}");
    assert_eq!(j["resolved"], serde_json::json!(["r.qual"]), "{j}");
    assert_eq!(j["applied"], false, "{j}");
    assert_eq!(w.refs(), before, "a dry run moves nothing");
    let planned = j["commit"].as_str().unwrap().to_string();
    let (ok, j) = json(&w.work, &["--apply"]);
    assert!(ok, "{j}");
    assert_eq!(j["applied"], true, "{j}");
    let now = git(&w.work, &["rev-parse", "pr/x"]);
    assert_eq!(now, j["commit"].as_str().unwrap());
    // the same inputs and the same --now make the same commit
    assert_eq!(now, planned);
    assert_eq!(git(&w.work, &["rev-parse", "pr/x^1"]), tip, "the old tip is kept as it is");
    assert_eq!(
        git(&w.work, &["rev-parse", "pr/x^2"]),
        git(&w.work, &["rev-parse", "origin/main"])
    );
    assert_eq!(git(&w.work, &["show", "pr/x:r.qual"]), "1\nm\nx");
    // the checked-out branch fast-forwarded: its files follow
    assert_eq!(std::fs::read_to_string(w.work.join("d.txt")).unwrap(), "d\n");
    assert_eq!(git(&w.work, &["status", "--porcelain"]), "");
    // once stood, there is nothing to merge
    let (ok, j) = json(&w.work, &[]);
    assert!(ok, "{j}");
    assert_eq!(j["state"], "already on the stand", "{j}");
}

/// A conflict in a file no one declared merge=union is a person's: refused, nothing moves.
#[test]
fn a_pull_request_branch_with_a_real_conflict_is_refused_and_left_alone() {
    let (w, _) = pr_world();
    git(&w.work, &["checkout", "-q", "-b", "pr/y", "origin/main~2"]);
    commit(&w.work, "a.txt", "a\nmine\n", "pr: a");
    git(&w.seed, &["checkout", "-q", "main"]);
    commit(&w.seed, "a.txt", "a\ntheirs\n", "main: a");
    git(&w.seed, &["push", "-q", "origin", "main"]);
    w.fetch();
    let before = w.refs();
    let (ok, j) = json(&w.work, &["--apply"]);
    assert!(!ok, "{j}");
    assert_eq!(j["state"], "refused", "{j}");
    assert!(j["refusals"].to_string().contains("a.txt"), "{j}");
    assert_eq!(w.refs(), before);
}

/// --merge is not taken with the rebase stand's own flags, nor with --rebase.
#[test]
fn merge_refuses_the_rebase_flags() {
    let (w, _) = pr_world();
    let o = cake(&w.work, &["--merge", "--flatten"]);
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("--flatten belongs to a rebase stand"));
    let o = cake(&w.work, &["--merge", "--rebase"]);
    assert!(!o.status.success());
}

/// origin's pr/x has a commit the local one lacks: a merge on the stale tip would be refused when
/// sent, so the stand refuses it now and moves nothing.
#[test]
fn a_pull_request_branch_behind_its_remote_copy_is_refused() {
    let (w, _) = pr_world();
    git(&w.seed, &["checkout", "-q", "pr/x"]);
    commit(&w.seed, "f.txt", "f\n", "pr: f");
    git(&w.seed, &["push", "-q", "origin", "pr/x"]);
    w.fetch();
    let before = w.refs();
    let (ok, j) = json(&w.work, &["--apply"]);
    assert!(!ok, "{j}");
    assert_eq!(j["state"], "refused", "{j}");
    assert!(j["refusals"].to_string().contains("origin/pr/x"), "{j}");
    assert_eq!(w.refs(), before);
}

// ---------------------------------------------------------------- the plan in the wip's own tree

/// `f.txt`: twenty lines, with `edit` made to them.
fn twenty(edit: impl Fn(&mut Vec<String>)) -> String {
    let mut l: Vec<String> = (1..=20).map(|n| format!("line {n}")).collect();
    edit(&mut l);
    l.join("\n") + "\n"
}

/// `cake ice` on the wip's own plan (`cake/live/pr.toml`) and lock, as CI runs it.
fn ice(work: &Path, check: bool) -> Output {
    let mut c = Command::new(env!("CARGO_BIN_EXE_cake"));
    c.current_dir(work)
        // the wip's own plan, named: a plan file found in the tree is refused unless --plan names it
        .args(["ice", "--repo", ".", "--wip", "HEAD", "--now", "1795953600"])
        .args(["--plan", LIVE, "--lock", "cake/live/cake.lock"])
        .envs(ENV);
    if check {
        c.arg("--check");
    }
    c.output().unwrap()
}

fn said(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

const LIVE: &str = "cake/live/pr.toml";

/// `world()`, whose wip also adds a line to `f.txt` after line 6 and rewrites line 15, cut by line
/// number into two slices by a plan that lives, iced, in the wip's own tree.
fn world_with_a_live_plan() -> W {
    let w = world();
    git(&w.seed, &["checkout", "-q", "main"]);
    commit(&w.seed, "f.txt", &twenty(|_| ()), "base f");
    git(&w.seed, &["push", "-q", "origin", "main"]);
    w.fetch();
    git(&w.work, &["rebase", "-q", "origin/main"]);
    let f = twenty(|l| {
        l[14] = "wip 15".into();
        l.insert(6, "wip 7".into());
    });
    commit(&w.work, "f.txt", &f, "wip: f");
    std::fs::create_dir_all(w.work.join("cake/live")).unwrap();
    write(
        &w.work,
        LIVE,
        "[meta]\nbase = \"origin/main\"\ntrunk = \"main\"\n\n\
         # the first slice was \"f.txt:+7\" when it was cut\n\
         [[slice]]\nid = \"one\"\ntake = [\"a.txt\", \"b.txt\", \"f.txt:+7\"]\n\n\
         [[slice]]\nid = \"two\"\ntake = [\"f.txt:-15\", \"f.txt:+16\"]\n\n\
         [fridge]\ntake = []\nnever = [\"cake/live/**\"]\n",
    );
    // the lock names a commit of the wip that already holds the plan
    git(&w.work, &["add", LIVE]);
    git(&w.work, &["commit", "-q", "-m", "wip: the plan"]);
    let o = ice(&w.work, false);
    assert!(o.status.success(), "{}", said(&o));
    git(&w.work, &["add", "cake/live/cake.lock"]);
    git(&w.work, &["commit", "-q", "-m", "wip: the lock"]);
    git(&w.work, &["push", "-q", "--force", "origin", "wip/bob"]);
    let o = ice(&w.work, true);
    assert!(o.status.success(), "{}", said(&o));
    w
}

impl W {
    fn main_writes_f(&self, text: &str) {
        git(&self.seed, &["checkout", "-q", "main"]);
        commit(&self.seed, "f.txt", text, "main: f");
        git(&self.seed, &["push", "-q", "origin", "main"]);
        self.fetch();
    }
}

#[test]
fn a_stand_over_a_main_that_moved_a_selectors_lines_still_passes_ice_check() {
    let w = world_with_a_live_plan();
    w.main_writes_f(&twenty(|l| {
        l.splice(0..0, ["main 1".to_string(), "main 2".to_string()]);
    }));
    let (ok, j) = json(&w.work, &["--wip", "wip/bob", "--flatten", "--apply"]);
    assert!(ok, "{j}");
    let plan = &j["applied"]["plan"];
    assert_eq!(plan["iced"], true, "{j}");
    assert_eq!(
        plan["moved"],
        serde_json::json!([
            "f.txt:+7 -> f.txt:+9",
            "f.txt:-15 -> f.txt:-17",
            "f.txt:+16 -> f.txt:+18"
        ])
    );
    // the plan and its lock are one commit on the stood wip, and nothing else is in it
    assert_eq!(
        j["applied"]["new_tip"].as_str().unwrap(),
        git(&w.work, &["rev-parse", "wip/bob"])
    );
    assert_eq!(
        git(&w.work, &["diff", "--name-only", "HEAD~1", "HEAD"]),
        "cake/live/cake.lock\ncake/live/pr.toml"
    );
    assert_eq!(git(&w.work, &["status", "--porcelain"]), "");
    let text = std::fs::read_to_string(w.work.join(LIVE)).unwrap();
    assert!(text.contains("# the first slice was \"f.txt:+7\""), "{text}");
    let o = ice(&w.work, true);
    assert!(o.status.success(), "{}", said(&o));
    // and a second move of main is followed from the lock this stand wrote
    git(&w.work, &["push", "-q", "--force", "origin", "wip/bob"]);
    git(&w.seed, &["fetch", "-q", "origin"]);
    w.main_writes_f(&twenty(|l| {
        l.splice(0..0, (1..=5).map(|n| format!("main {n}")));
    }));
    let (ok, j) = json(&w.work, &["--wip", "wip/bob", "--flatten", "--apply"]);
    assert!(ok, "{j}");
    assert_eq!(j["applied"]["plan"]["iced"], true, "{j}");
    let o = ice(&w.work, true);
    assert!(o.status.success(), "{}", said(&o));
}

#[test]
fn a_selector_whose_own_line_the_stand_changed_leaves_the_plan_and_says_so() {
    let w = world_with_a_live_plan();
    let before = std::fs::read_to_string(w.work.join(LIVE)).unwrap();
    // main makes the same change to line 15: it merges cleanly, and base line 15 is gone
    w.main_writes_f(&twenty(|l| l[14] = "wip 15".into()));
    let (ok, j) = json(&w.work, &["--wip", "wip/bob", "--flatten", "--apply"]);
    assert!(ok, "{j}");
    let plan = &j["applied"]["plan"];
    assert_eq!(plan["iced"], false, "{j}");
    assert!(plan["why"].as_str().unwrap().contains("f.txt:-15"), "{j}");
    assert_eq!(std::fs::read_to_string(w.work.join(LIVE)).unwrap(), before);
    assert!(
        j["applied"]["not_done"].to_string().contains("cake sync"),
        "{j}"
    );
}
