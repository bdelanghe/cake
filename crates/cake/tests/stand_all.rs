//! `cake stand --all`: every wip of a targets file is stood on its own. A wip that main left
//! behind is flattened onto it, re-iced and pushed with a lease through `cake stand --push`'s
//! steps; one that would conflict is left exactly as it was and reported; one not behind is
//! skipped; an Empathic one is stood in its clone and never pushed. Every test builds throwaway
//! repos in a temp dir: per target a bare `origin`, a `seed` clone that plays everyone else, a
//! `work` clone on the wip (the serving clone) and the cake's directory beside it (outside the
//! clone, so the clone stays clean), plus a fake gh that answers the one read the push makes.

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

const PLAN: &str = "[meta]\nbase='origin/main'\ntrunk='main'\n[[slice]]\nid='one'\ntake=['a.txt']\n[[slice]]\nid='two'\ntake=['b.txt']\n[fridge]\ntake=[]\n";

/// The fake gh: the repository read answers with main as the default branch and the asked name
/// as GitHub's own; anything else is a 404. Every call is logged.
const GH: &str = r#"#!/bin/sh
echo "gh $*" >> 'ROOT/calls.log'
cat > /dev/null
r=''
for a in "$@"; do case "$a" in repos/*) r="${a#repos/}" ;; esac; done
case "$*" in
  *\ repos/*\ -i) printf 'HTTP/2.0 200 OK\n\n{"default_branch":"main","full_name":"%s"}' "$r" ;;
  *) printf 'HTTP/2.0 404 Not Found\n\n{}' ;;
esac
"#;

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

fn commit(d: &Path, f: &str, text: &str, msg: &str) -> String {
    std::fs::write(d.join(f), text).unwrap();
    git(d, &["add", f]);
    git(d, &["commit", "-q", "-m", msg]);
    git(d, &["rev-parse", "HEAD"])
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

struct Target {
    repo: String,
    origin: PathBuf,
    seed: PathBuf,
    work: PathBuf,
    dir: PathBuf,
}

impl Target {
    fn origin_wip(&self) -> String {
        git(&self.origin, &["rev-parse", "refs/heads/wip/bob"])
    }
    fn origin_refs(&self) -> String {
        git(
            &self.origin,
            &["for-each-ref", "--format=%(refname) %(objectname)"],
        )
    }
    /// the clone's own branches and its checkout: what "left exactly as it was" means
    fn work_state(&self) -> String {
        format!(
            "{}\n{}\n{}",
            git(
                &self.work,
                &["for-each-ref", "--format=%(refname) %(objectname)", "refs/heads"]
            ),
            git(&self.work, &["rev-parse", "HEAD"]),
            git(&self.work, &["status", "--porcelain", "--untracked-files=all"])
        )
    }
    fn local_wip(&self) -> String {
        git(&self.work, &["rev-parse", "refs/heads/wip/bob"])
    }
    fn is_ancestor(&self, a: &str, b: &str) -> bool {
        Command::new("git")
            .arg("-C")
            .arg(&self.work)
            .args(["merge-base", "--is-ancestor", a, b])
            .envs(ENV)
            .status()
            .unwrap()
            .success()
    }
}

struct W {
    t: tempfile::TempDir,
    gh: PathBuf,
    targets: Vec<Target>,
}

/// How main moves after the wip was pushed: not at all, by a new file (the stand is clean), or by
/// a change to the line the wip changed (the stand conflicts).
#[derive(Clone, Copy, PartialEq)]
enum Main {
    Still,
    Clean,
    Conflict,
}

fn world(specs: &[(&str, Main)]) -> W {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let gh = root.join("gh");
    std::fs::write(&gh, GH.replace("ROOT", &root.display().to_string())).unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut targets = vec![];
    for (i, (repo, main)) in specs.iter().enumerate() {
        let origin = root.join(format!("origin{i}.git"));
        let seed = root.join(format!("seed{i}"));
        let work = root.join(format!("work{i}"));
        let dir = root.join(format!("cake{i}"));
        git(
            root,
            &["init", "-q", "--bare", "-b", "main", origin.to_str().unwrap()],
        );
        git(root, &["init", "-q", "-b", "main", seed.to_str().unwrap()]);
        git(&seed, &["remote", "add", "origin", origin.to_str().unwrap()]);
        commit(&seed, "a.txt", "a\n", "base a");
        commit(&seed, "b.txt", "b\n", "base b");
        git(&seed, &["push", "-q", "origin", "main"]);
        git(&seed, &["checkout", "-q", "-b", "wip/bob"]);
        // one commit on main: a wip is only ever one commit (cake_core::wip_on_base)
        std::fs::write(seed.join("a.txt"), "a\nwip a\n").unwrap();
        git(&seed, &["add", "a.txt"]);
        commit(&seed, "b.txt", "b\nwip b\n", "wip: a and b");
        git(&seed, &["push", "-q", "origin", "wip/bob"]);
        git(
            root,
            &["clone", "-q", origin.to_str().unwrap(), work.to_str().unwrap()],
        );
        git(&work, &["checkout", "-q", "wip/bob"]);
        git(&seed, &["checkout", "-q", "main"]);
        match main {
            Main::Still => {}
            Main::Clean => {
                commit(&seed, "d.txt", "d\n", "main: d");
            }
            Main::Conflict => {
                commit(&seed, "a.txt", "a\nmain a\n", "main: a");
            }
        }
        git(&seed, &["push", "-q", "origin", "main"]);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("plan.toml"), PLAN).unwrap();
        targets.push(Target {
            repo: repo.to_string(),
            origin,
            seed,
            work,
            dir,
        });
    }
    let file: String = targets
        .iter()
        .map(|x| {
            format!(
                "[[wip]]\nrepo = '{}'\nclone = '{}'\nbranch = 'wip/bob'\ndir = '{}'\n\n",
                x.repo,
                x.work.display(),
                x.dir.display()
            )
        })
        .collect();
    std::fs::write(root.join("targets.toml"), file).unwrap();
    W { t, gh, targets }
}

impl W {
    fn cake(&self, more: &[&str]) -> Output {
        let targets = self.t.path().join("targets.toml");
        Command::new(env!("CARGO_BIN_EXE_cake"))
            .current_dir(self.t.path())
            .args(["stand", "--all", "--targets", targets.to_str().unwrap()])
            .args(["--now", "1795953600"])
            .args(more)
            .env("CAKE_GH", &self.gh)
            .envs(ENV)
            .output()
            .unwrap()
    }
    fn json(&self, more: &[&str]) -> (bool, Value) {
        let mut a = vec!["--json"];
        a.extend(more);
        let o = self.cake(&a);
        let v = serde_json::from_slice(&o.stdout).unwrap_or_else(|e| panic!("{e}: {}", text(&o)));
        (o.status.success(), v)
    }
    fn calls(&self) -> String {
        std::fs::read_to_string(self.t.path().join("calls.log")).unwrap_or_default()
    }
}

#[test]
fn a_conflicting_wip_is_left_as_it_was_and_the_next_one_is_stood_and_pushed() {
    let w = world(&[("o/b", Main::Conflict), ("o/a", Main::Clean)]);
    let (b, a) = (&w.targets[0], &w.targets[1]);
    let a_old = a.origin_wip();
    let (b_origin, b_work) = (b.origin_refs(), b.work_state());

    let (ok, v) = w.json(&["--apply"]);
    assert!(!ok, "a wip left untouched makes the exit nonzero: {v}");

    // the conflicting wip: reported with its reason, nothing moved, no side ref written
    assert_eq!(v[0]["repo"], "o/b", "{v}");
    assert_eq!(v[0]["state"], "left-untouched", "{v}");
    let why = v[0]["reason"].as_str().unwrap();
    assert!(why.contains("conflict") && why.contains("a.txt"), "{why}");
    assert_eq!(b.origin_refs(), b_origin, "origin of the conflicting wip unchanged");
    assert_eq!(b.work_state(), b_work, "its clone's branches and checkout unchanged");
    assert!(!b.dir.join("cake.lock").exists(), "and nothing was re-iced");

    // the other one, after it: stood on the new main, re-iced, pushed with a lease
    assert_eq!(v[1]["repo"], "o/a", "{v}");
    assert_eq!(v[1]["state"], "stood-and-pushed", "{v}");
    assert_eq!(v[1]["from"], a_old.as_str());
    let new = a.origin_wip();
    assert_ne!(new, a_old);
    assert_eq!(v[1]["to"], new.as_str());
    assert_eq!(a.local_wip(), new, "origin holds the clone's stood wip");
    let main = git(&a.seed, &["rev-parse", "main"]);
    assert!(a.is_ancestor(&main, &new), "the stood wip has the new main");
    assert_eq!(
        git(&a.work, &["show", &format!("{new}:a.txt")]),
        "a\nwip a",
        "the wip's change is kept"
    );
    assert_eq!(git(&a.work, &["show", &format!("{new}:d.txt")]), "d");
    assert!(a.dir.join("cake.lock").is_file(), "re-iced after the stand");
    // the backups keep the old tip, and are named in the outcome
    let backups = v[1]["backups"].as_array().unwrap();
    assert!(!backups.is_empty(), "{v}");
    let kept = git(
        &a.work,
        &[
            "for-each-ref",
            "--points-at",
            &a_old,
            "--format=%(refname:short)",
            "refs/heads/backup/",
        ],
    );
    assert!(kept.starts_with("backup/wip-20261129-120000"), "{kept}");
    assert!(w.calls().contains("repos/o/a -i"), "{}", w.calls());
    assert!(!w.calls().contains("repos/o/b"), "{}", w.calls());
}

#[test]
fn a_wip_that_is_not_behind_is_skipped_and_nothing_is_pushed() {
    let w = world(&[("o/r", Main::Still)]);
    let x = &w.targets[0];
    let (origin, work) = (x.origin_refs(), x.work_state());
    let (ok, v) = w.json(&["--apply"]);
    assert!(ok, "{v}");
    assert_eq!(v[0]["state"], "not-behind", "{v}");
    assert_eq!(x.origin_refs(), origin);
    assert_eq!(x.work_state(), work);
    assert_eq!(w.calls(), "", "GitHub was not asked anything");
    let o = w.cake(&["--apply"]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(text(&o).contains("o/r wip/bob: not behind origin/main"), "{}", text(&o));
}

/// A wip that has its stand but carries two commits is flattened all the same: the stand plus one
/// commit with the wip's tree (bobby, 2026-12-15: "make sure that wip is only one commit").
#[test]
fn a_wip_of_two_commits_on_an_unmoved_main_is_flattened_to_one() {
    let w = world(&[("o/r", Main::Still)]);
    let x = &w.targets[0];
    git(&x.seed, &["checkout", "-q", "wip/bob"]);
    // a file the plan takes, so the re-ice after the flatten assigns every change
    commit(&x.seed, "a.txt", "a, again\n", "wip: a again");
    git(&x.seed, &["push", "-q", "origin", "wip/bob"]);
    git(&x.work, &["fetch", "-q", "origin", "wip/bob"]);
    git(&x.work, &["merge", "-q", "--ff-only", "FETCH_HEAD"]);
    let two = x.origin_wip();
    let tree = git(&x.origin, &["rev-parse", &format!("{two}^{{tree}}")]);
    let main = git(&x.origin, &["rev-parse", "refs/heads/main"]);
    let (ok, v) = w.json(&[]);
    assert!(ok, "{v}");
    assert_eq!(v[0]["state"], "would-stand", "{v}");
    assert_eq!(x.origin_wip(), two, "a dry run sends nothing");
    let (ok, v) = w.json(&["--apply"]);
    assert!(ok, "{v}");
    assert_eq!(v[0]["state"], "stood-and-pushed", "{v}");
    let one = x.origin_wip();
    assert_ne!(one, two);
    assert_eq!(git(&x.origin, &["rev-parse", &format!("{one}^")]), main, "one commit on main");
    assert_eq!(git(&x.origin, &["rev-parse", &format!("{one}^{{tree}}")]), tree, "the same tree");
}

/// A dry run fetches (objects and the two remote-tracking refs), and changes no branch of the
/// clone, no plan file and nothing on origin.
#[test]
fn a_dry_run_moves_no_branch_no_plan_file_and_nothing_on_origin() {
    let w = world(&[("o/r", Main::Clean)]);
    let x = &w.targets[0];
    let (origin, work) = (x.origin_refs(), x.work_state());
    let (ok, v) = w.json(&[]);
    assert!(ok, "{v}");
    assert_eq!(v[0]["state"], "would-stand", "{v}");
    assert_eq!(x.origin_refs(), origin);
    assert_eq!(x.work_state(), work);
    assert_eq!(std::fs::read_to_string(x.dir.join("plan.toml")).unwrap(), PLAN);
    assert!(!x.dir.join("cake.lock").exists());
}

/// A local wip with a commit origin never had is not stood: the flatten would carry it and the
/// push would publish it. Nothing moves, here or on origin.
#[test]
fn a_local_commit_origin_never_had_is_left_for_its_owner() {
    let w = world(&[("o/r", Main::Clean)]);
    let x = &w.targets[0];
    let mine = commit(&x.work, "c.txt", "mine\n", "not pushed");
    let (origin, work) = (x.origin_refs(), x.work_state());
    let (ok, v) = w.json(&["--apply"]);
    assert!(!ok, "{v}");
    assert_eq!(v[0]["state"], "left-untouched", "{v}");
    let why = v[0]["reason"].as_str().unwrap();
    assert!(why.contains("lacks") && why.contains(&mine[..12]), "{why}");
    assert_eq!(x.origin_refs(), origin);
    assert_eq!(x.work_state(), work);
    assert_eq!(w.calls(), "", "GitHub was not asked anything");
}

/// Origin's wip is overwritten by a commit that does not hold the old one (b.txt's change is gone).
fn origin_overwrites_the_wip(x: &Target) {
    git(&x.seed, &["checkout", "-q", "-B", "wip/bob", "main~1"]);
    commit(&x.seed, "a.txt", "a\nwip a again\n", "wip: a again");
    git(&x.seed, &["push", "-q", "origin", "+wip/bob"]);
    git(&x.seed, &["checkout", "-q", "main"]);
}

/// Origin's wip moves forward: one commit more, on top of what it was.
fn origin_adds_to_the_wip(x: &Target) {
    git(&x.seed, &["checkout", "-q", "wip/bob"]);
    commit(&x.seed, "a.txt", "a\nwip a\nmore\n", "wip: more");
    git(&x.seed, &["push", "-q", "origin", "wip/bob"]);
    git(&x.seed, &["checkout", "-q", "main"]);
}

fn main_moves_on(x: &Target) {
    // another text each time, so main can move more than once
    let was = git(&x.seed, &["rev-parse", "main"]);
    commit(&x.seed, "e.txt", &was, "main: e");
    git(&x.seed, &["push", "-q", "origin", "main"]);
}

/// Two passes stand an Empathic wip, main moving between them and nothing pushed: the wip is a
/// stand made of a stand, so its recorded source is a commit origin never had.
fn stood_twice(w: &W, x: &Target) -> String {
    let (ok, v) = w.json(&["--apply"]);
    assert!(ok, "{v}");
    let one = x.local_wip();
    main_moves_on(x);
    let (ok, v) = w.json(&["--apply"]);
    assert!(ok, "{v}");
    let two = x.local_wip();
    assert_ne!(one, two);
    assert_eq!(git(&x.work, &["rev-parse", &format!("refs/cake/flat/{two}")]), one);
    two
}

/// `cake stand --flatten --apply` in the clone, as a person runs it: it leaves the flatten's
/// recorded source and no record of `cake stand --all`'s.
fn flatten_by_hand(x: &Target) -> String {
    git(&x.work, &["fetch", "-q", "origin"]);
    let o = Command::new(env!("CARGO_BIN_EXE_cake"))
        .current_dir(&x.work)
        .args(["stand", "--flatten", "--apply", "--repo", ".", "--now", "1795953600"])
        .envs(ENV)
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", text(&o));
    x.local_wip()
}

/// The wip is now one commit on main holding origin's present wip, and a backup keeps `stood`.
fn stood_again_from_origin(x: &Target, stood: &str, v: &Value) {
    let (now, main) = (x.local_wip(), git(&x.seed, &["rev-parse", "main"]));
    assert_ne!(now, stood, "{v}");
    assert_eq!(git(&x.work, &["rev-parse", &format!("{now}^")]), main);
    assert_eq!(git(&x.work, &["show", &format!("{now}:a.txt")]), "a\nwip a\nmore");
    assert_eq!(git(&x.work, &["show", &format!("{now}:b.txt")]), "b\nwip b");
    let kept = git(&x.work, &["branch", "--list", "backup/wip-*", "--points-at", stood]);
    assert!(!kept.is_empty(), "the earlier stand is kept: {v}");
    assert!(v[0]["reason"].as_str().unwrap().contains("set aside"), "{v}");
}

/// The wip was left as it is, and nothing was sent.
fn left(w: &W, x: &Target, case: &str) -> String {
    let (origin, work) = (x.origin_refs(), x.work_state());
    let (ok, v) = w.json(&["--apply"]);
    assert!(!ok, "{case}: {v}");
    assert_eq!(v[0]["state"], "left-untouched", "{case}: {v}");
    let why = v[0]["reason"].as_str().unwrap().to_string();
    assert!(why.contains("lacks"), "{case}: {v}");
    assert_eq!(x.origin_refs(), origin, "{case}");
    assert_eq!(x.work_state(), work, "{case}");
    why
}

#[test]
fn an_unpushed_stand_of_a_stand_is_set_aside_and_made_again() {
    let w = world(&[("empathic/r", Main::Clean)]);
    let x = &w.targets[0];
    let first = x.origin_wip();
    let stood = stood_twice(&w, x);
    let record = format!("refs/cake/stood-from/{stood}/wip/bob");
    assert_eq!(git(&x.work, &["rev-parse", &record]), first, "recorded");
    origin_adds_to_the_wip(x);
    let (origin, work) = (x.origin_refs(), x.work_state());
    let (ok, v) = w.json(&[]);
    assert!(ok, "{v}");
    assert_eq!(v[0]["state"], "would-stand", "{v}");
    assert_eq!(x.work_state(), work, "a dry run moves nothing");
    let (ok, v) = w.json(&["--apply"]);
    assert!(ok, "{v}");
    assert_eq!(v[0]["state"], "stood-push-waits-signature", "{v}");
    assert!(v[0]["reason"].as_str().unwrap().contains("signature"), "{v}");
    stood_again_from_origin(x, &stood, &v);
    assert_eq!(x.origin_refs(), origin, "nothing was pushed");
    assert_eq!(w.calls(), "", "no push was prepared");
    let work = x.work_state();
    let (ok, v) = w.json(&["--apply"]);
    assert!(ok, "{v}");
    assert_eq!(x.work_state(), work, "again: nothing more to stand");
}

/// One pass more, with nothing moved: the same tip, no new backup, still waiting.
fn stays(w: &W, x: &Target) {
    let work = x.work_state();
    let (ok, v) = w.json(&["--apply"]);
    assert!(ok, "{v}");
    assert_eq!(v[0]["state"], "stood-push-waits-signature", "{v}");
    assert_eq!(x.work_state(), work, "{v}");
}

#[test]
fn an_unpushed_stand_of_a_stand_is_kept_while_nothing_moves() {
    let w = world(&[("empathic/r", Main::Clean)]);
    let x = &w.targets[0];
    stood_twice(&w, x);
    stays(&w, x);
}

/// A wip that keeps its iced plan in its own tree is stood as two commits, the flatten and the
/// plan: that stand is kept too, the first one and one made of it.
#[test]
fn an_unpushed_stand_with_a_plan_in_its_tree_is_kept_while_nothing_moves() {
    let w = world(&[("empathic/r", Main::Clean)]);
    let x = &w.targets[0];
    let (plan, lock) = ("cake/live/pr.toml", "cake/live/cake.lock");
    std::fs::create_dir_all(x.work.join("cake/live")).unwrap();
    commit(&x.work, plan, &format!("{PLAN}never=['cake/live/**']\n"), "wip: the plan");
    let o = Command::new(env!("CARGO_BIN_EXE_cake"))
        .current_dir(&x.work)
        .args(["ice", "--repo", ".", "--wip", "HEAD", "--now", "1795953600"])
        .args(["--plan", plan, "--lock", lock])
        .envs(ENV)
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", text(&o));
    git(&x.work, &["add", lock]);
    git(&x.work, &["commit", "-q", "-m", "wip: the lock"]);
    git(&x.work, &["push", "-q", "origin", "wip/bob"]);
    // the wip's own plan is the only one
    std::fs::remove_file(x.dir.join("plan.toml")).unwrap();

    let two_commits = |tip: &str| {
        let main = git(&x.seed, &["rev-parse", "main"]);
        assert_eq!(git(&x.work, &["rev-parse", &format!("{tip}~2")]), main);
    };
    let (ok, v) = w.json(&["--apply"]);
    assert!(ok, "{v}");
    let one = x.local_wip();
    two_commits(&one);
    stays(&w, x);

    main_moves_on(x);
    let (ok, v) = w.json(&["--apply"]);
    assert!(ok, "{v}");
    let two = x.local_wip();
    two_commits(&two);
    assert_eq!(git(&x.work, &["rev-parse", &format!("refs/cake/flat/{two}")]), one);
    stays(&w, x);
}

#[test]
fn a_stand_with_no_record_is_proven_by_making_it_again() {
    let w = world(&[("o/r", Main::Clean)]);
    let x = &w.targets[0];
    flatten_by_hand(x);
    main_moves_on(x);
    let stood = flatten_by_hand(x);
    assert_eq!(git(&x.work, &["for-each-ref", "refs/cake/stood-from/"]), "");
    origin_adds_to_the_wip(x);
    let (ok, v) = w.json(&["--apply"]);
    assert!(ok, "{v}");
    assert_eq!(v[0]["state"], "stood-and-pushed", "{v}");
    stood_again_from_origin(x, &stood, &v);
    assert_eq!(x.origin_wip(), x.local_wip());
}

/// Origin's wip was overwritten: the unpushed stand may be all that still stands what it held, so
/// it stays, with or without cake's record, and the reason says what happened when cake knows.
#[test]
fn a_stand_of_an_overwritten_origin_wip_is_left_for_its_owner() {
    let w = world(&[("empathic/r", Main::Clean)]);
    let x = &w.targets[0];
    let (ok, v) = w.json(&["--apply"]);
    assert!(ok, "{v}");
    origin_overwrites_the_wip(x);
    let why = left(&w, x, "recorded");
    assert!(why.contains("overwritten"), "{why}");
    let line = text(&w.cake(&["--apply"]));
    assert!(line.contains("left untouched") && line.contains("overwritten"), "{line}");

    let w = world(&[("o/r", Main::Clean)]);
    let x = &w.targets[0];
    flatten_by_hand(x);
    origin_overwrites_the_wip(x);
    left(&w, x, "no record");
}

/// The record is of a commit and the wip it was made for: another wip someone points at that
/// commit is their choice, and a record that names no wip proves nothing.
#[test]
fn a_record_for_another_wip_or_for_none_proves_nothing() {
    let w = world(&[("empathic/r", Main::Clean)]);
    let x = &w.targets[0];
    let first = x.origin_wip();
    let stood = stood_twice(&w, x);
    // origin's wip/b descends from what the stand was made of, so only the wip's name differs
    git(&x.seed, &["checkout", "-q", "-b", "wip/b", &first]);
    commit(&x.seed, "a.txt", "a\nwip a\nb's\n", "wip/b");
    git(&x.seed, &["push", "-q", "origin", "wip/b"]);
    git(&x.work, &["branch", "wip/b", &stood]);
    let targets = w.t.path().join("targets.toml");
    let bob = std::fs::read_to_string(&targets).unwrap();
    std::fs::write(&targets, bob.replace("'wip/bob'", "'wip/b'")).unwrap();
    left(&w, x, "another wip");
    assert_eq!(git(&x.work, &["rev-parse", "refs/heads/wip/b"]), stood);

    std::fs::write(&targets, bob).unwrap();
    let record = format!("refs/cake/stood-from/{stood}");
    git(&x.work, &["update-ref", "-d", &format!("{record}/wip/bob")]);
    git(&x.work, &["update-ref", &record, &first]);
    left(&w, x, "no wip named");
}

/// What looks like cake's stand and is not only that is a person's, and stops the stand.
#[test]
fn a_persons_work_on_or_in_a_stand_is_never_set_aside() {
    let amend = |x: &Target| {
        std::fs::write(x.work.join("b.txt"), "b\nmine\n").unwrap();
        git(&x.work, &["commit", "-q", "-a", "--amend", "--no-edit"]);
    };
    for case in ["on top", "amended", "decided", "carried"] {
        let w = world(&[("o/r", Main::Clean)]);
        let x = &w.targets[0];
        if case == "carried" {
            commit(&x.work, "c.txt", "mine\n", "not pushed");
        }
        let one = flatten_by_hand(x);
        main_moves_on(x);
        flatten_by_hand(x);
        match case {
            "on top" => {
                commit(&x.work, "c.txt", "mine\n", "not pushed");
            }
            // cake's message and author, another commit
            "amended" => amend(x),
            // a resolved flatten: cake recorded its source, and the tree holds a person's choice
            "decided" => {
                amend(x);
                let r = format!("refs/cake/flat/{}", x.local_wip());
                git(&x.work, &["update-ref", &r, &one]);
            }
            _ => {}
        }
        origin_adds_to_the_wip(x);
        left(&w, x, case);
    }
}

/// The re-ice fails (a lock file `cake sync` cannot read): the stand is undone, the wip and its
/// checkout are back where they were, the plan files are as they were, the backups stay, and
/// nothing is pushed.
#[test]
fn a_failed_re_ice_undoes_the_stand() {
    let w = world(&[("o/r", Main::Clean)]);
    let x = &w.targets[0];
    std::fs::write(x.dir.join("cake.lock"), "not a lock\n").unwrap();
    let (origin, old) = (x.origin_refs(), x.local_wip());
    let (ok, v) = w.json(&["--apply"]);
    assert!(!ok, "{v}");
    assert_eq!(v[0]["state"], "reice-failed", "{v}");
    let why = v[0]["reason"].as_str().unwrap();
    assert!(why.contains("the stand was undone"), "{why}");
    assert_eq!(x.local_wip(), old);
    assert_eq!(git(&x.work, &["rev-parse", "HEAD"]), old);
    assert_eq!(git(&x.work, &["status", "--porcelain"]), "", "the checkout went back too");
    assert_eq!(
        std::fs::read_to_string(x.dir.join("cake.lock")).unwrap(),
        "not a lock\n"
    );
    assert_eq!(x.origin_refs(), origin, "nothing pushed");
    assert!(!v[0]["backups"].as_array().unwrap().is_empty(), "{v}");
}

/// Another standing run holds the clone (a flock on its lock file, as a run in another process
/// has): this one leaves the wip to it and says the cause is the lock. Once the holder lets go
/// (or exits), the next run takes it; a lock file nobody holds is free whatever pid it names.
#[test]
fn a_clone_another_run_holds_is_left_to_it() {
    let w = world(&[("o/r", Main::Clean)]);
    let x = &w.targets[0];
    let lock = x.work.join(".git/cake-stand.lock");
    std::fs::write(&lock, format!("{}\n", std::process::id())).unwrap();
    let holder = std::fs::OpenOptions::new().read(true).write(true).open(&lock).unwrap();
    holder.lock().unwrap();
    let (origin, work) = (x.origin_refs(), x.work_state());
    let (ok, v) = w.json(&["--apply"]);
    assert!(ok, "a clone another run holds is that run's, not a failure: {v}");
    assert_eq!(v[0]["state"], "left-untouched", "{v}");
    assert_eq!(v[0]["transient"], "lock", "{v}");
    assert!(v[0]["reason"].as_str().unwrap().contains("another standing run"), "{v}");
    assert_eq!(x.origin_refs(), origin);
    assert_eq!(x.work_state(), work);
    assert_eq!(
        std::fs::read_to_string(&lock).unwrap(),
        format!("{}\n", std::process::id()),
        "the holder's lock is left as it was"
    );
    // the holder lets go; its file still names a pid, which is not the lock
    drop(holder);
    let (ok, v) = w.json(&["--apply"]);
    assert!(ok, "{v}");
    assert_eq!(v[0]["state"], "stood-and-pushed", "{v}");
    assert!(v[0].get("transient").is_none(), "{v}");
    assert_eq!(std::fs::read_to_string(&lock).unwrap(), "", "released after the run, the file kept");
}

/// Origin has no wip (never pushed, or deleted there): a real failure, not a skip. No
/// `transient`, the exit is nonzero, and nothing moves.
#[test]
fn origin_without_the_wip_is_a_real_failure_not_a_skip() {
    let w = world(&[("o/r", Main::Clean)]);
    let x = &w.targets[0];
    git(&x.origin, &["update-ref", "-d", "refs/heads/wip/bob"]);
    let work = x.work_state();
    let (ok, v) = w.json(&["--apply"]);
    assert!(!ok, "{v}");
    assert_eq!(v[0]["state"], "left-untouched", "{v}");
    assert!(v[0].get("transient").is_none(), "{v}");
    assert!(v[0]["reason"].as_str().unwrap().contains("origin has no wip/bob"), "{v}");
    assert_eq!(x.work_state(), work);
}

/// Origin cannot be read at all: a skip (`transient: "fetch"`), which `cake stand --all`, keeping
/// no count of passes, still exits nonzero for.
#[test]
fn origin_that_cannot_be_read_is_a_skip_that_still_fails_stand_all() {
    let w = world(&[("o/r", Main::Clean)]);
    let x = &w.targets[0];
    git(&x.work, &["remote", "set-url", "origin", "/nonexistent/origin.git"]);
    let work = x.work_state();
    let (ok, v) = w.json(&["--apply"]);
    assert!(!ok, "{v}");
    assert_eq!(v[0]["transient"], "fetch", "{v}");
    assert_eq!(x.work_state(), work);
}

/// The stand moved the wip, and another hand committed on top of the stand's commit before the
/// stand checked it: `stand-failed`, NOT undone (that would drop their commit), and the reason
/// says so. The wip is not checked out anywhere here, so nothing resets it back.
#[test]
fn a_commit_on_top_of_the_stand_is_kept_and_the_stand_reported_failed() {
    let w = world(&[("o/r", Main::Clean)]);
    let x = &w.targets[0];
    git(&x.work, &["checkout", "-q", "--detach"]);
    let origin = x.origin_refs();
    let marker = w.t.path().join("on-top");
    let hook = x.work.join(".git/hooks/reference-transaction");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(
        &hook,
        format!(
            "#!/bin/sh\n[ \"$1\" = committed ] || exit 0\n[ -e '{m}' ] && exit 0\nwhile read old new ref; do\n  if [ \"$ref\" = refs/heads/wip/bob ]; then\n    : > '{m}'\n    c=$(git commit-tree \"$new^{{tree}}\" -p \"$new\" -m 'theirs, on top')\n    git update-ref refs/heads/wip/bob \"$c\" \"$new\"\n    echo \"$c\" > '{m}'\n  fi\ndone\n",
            m = marker.display()
        ),
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let (ok, v) = w.json(&["--apply"]);
    assert!(!ok, "{v}");
    let theirs = std::fs::read_to_string(&marker).unwrap().trim().to_string();
    assert!(!theirs.is_empty(), "the hook ran");
    assert_eq!(v[0]["state"], "stand-failed", "{v}");
    let why = v[0]["reason"].as_str().unwrap();
    assert!(why.contains("committed on top") && why.contains("NOT undone"), "{why}");
    assert_eq!(x.local_wip(), theirs, "their commit is kept");
    assert_eq!(x.origin_refs(), origin, "nothing pushed");
}

/// Someone commits on the wip after the report and before the stand moves it: apply's
/// compare-and-swap refuses, and the wip is NOT put back to its old tip (that would drop the
/// commit): it is left at the new commit, and the outcome says it moved.
#[test]
fn a_commit_made_on_the_wip_during_the_stand_is_kept() {
    let w = world(&[("o/r", Main::Clean)]);
    a_commit_made_during_the_pass_is_kept(&w, &w.targets[0]);
}

/// The same while an earlier stand is set aside: what was proven cake's own is the old tip only.
#[test]
fn a_commit_made_on_a_stand_while_it_is_set_aside_is_kept() {
    let w = world(&[("empathic/r", Main::Clean)]);
    let x = &w.targets[0];
    stood_twice(&w, x);
    // it is set aside only once something has moved
    main_moves_on(x);
    a_commit_made_during_the_pass_is_kept(&w, x);
}

fn a_commit_made_during_the_pass_is_kept(w: &W, x: &Target) {
    let (origin, old) = (x.origin_refs(), x.local_wip());
    // the other hand's commit, on top of the wip, made now and moved in later
    let tree = git(&x.work, &["rev-parse", &format!("{old}^{{tree}}")]);
    let theirs = git(&x.work, &["commit-tree", &tree, "-p", &old, "-m", "theirs, during the stand"]);
    // the moment: the stand creates its backup branch just before it moves the wip. A
    // reference-transaction hook in the clone moves the wip to their commit right then, once.
    let marker = w.t.path().join("moved");
    let hook = x.work.join(".git/hooks/reference-transaction");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(
        &hook,
        format!(
            "#!/bin/sh\n[ \"$1\" = committed ] || exit 0\ngrep -q ' refs/heads/backup/' || exit 0\n[ -e '{m}' ] && exit 0\n: > '{m}'\ngit update-ref refs/heads/wip/bob {theirs} {old}\n",
            m = marker.display()
        ),
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let (ok, v) = w.json(&["--apply"]);
    assert!(!ok, "{v}");
    assert!(marker.exists(), "the hook ran: the wip moved during the stand");
    assert_eq!(v[0]["state"], "left-untouched", "{v}");
    let why = v[0]["reason"].as_str().unwrap();
    assert!(why.contains("moved while it was being stood") && why.contains(&theirs), "{why}");
    assert!(!why.contains("the stand was undone"), "{why}");
    assert_eq!(x.local_wip(), theirs, "their commit is kept, not reset away");
    assert_eq!(x.origin_refs(), origin, "nothing pushed");
}

#[test]
fn a_second_run_is_a_no_op() {
    let w = world(&[("o/r", Main::Clean)]);
    let x = &w.targets[0];
    let (ok, v) = w.json(&["--apply"]);
    assert!(ok, "{v}");
    assert_eq!(v[0]["state"], "stood-and-pushed", "{v}");
    let (origin, work) = (x.origin_refs(), x.work_state());
    let lock = std::fs::read(x.dir.join("cake.lock")).unwrap();
    let (ok, v) = w.json(&["--apply"]);
    assert!(ok, "{v}");
    assert_eq!(v[0]["state"], "not-behind", "{v}");
    assert_eq!(x.origin_refs(), origin);
    assert_eq!(x.work_state(), work);
    assert_eq!(std::fs::read(x.dir.join("cake.lock")).unwrap(), lock);
}

#[test]
fn origin_moved_between_the_read_and_the_push_is_refused_and_origin_keeps_theirs() {
    let w = world(&[("o/r", Main::Clean)]);
    let x = &w.targets[0];
    // someone else's commit, on origin under another branch
    git(&x.seed, &["checkout", "-q", "-b", "theirs", "main"]);
    let theirs = commit(&x.seed, "e.txt", "e\n", "theirs");
    git(&x.seed, &["push", "-q", "origin", "theirs"]);
    // the race: after cake read origin and before git sends, origin's wip moves. A pre-push hook
    // in the clone runs exactly then.
    let hook = x.work.join(".git/hooks/pre-push");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(
        &hook,
        format!(
            "#!/bin/sh\ngit --git-dir='{}' update-ref refs/heads/wip/bob {theirs}\nexit 0\n",
            x.origin.display()
        ),
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let (ok, v) = w.json(&["--apply"]);
    assert!(!ok, "{v}");
    assert_eq!(v[0]["state"], "stood-push-refused", "{v}");
    let why = v[0]["reason"].as_str().unwrap();
    assert!(why.contains("did not accept"), "{why}");
    assert_eq!(x.origin_wip(), theirs, "origin keeps the commit pushed in the race");
}

#[test]
fn an_empathic_wip_is_stood_in_its_clone_and_never_pushed() {
    let w = world(&[("empathic/r", Main::Clean)]);
    let x = &w.targets[0];
    let (old, origin) = (x.origin_wip(), x.origin_refs());
    let (ok, v) = w.json(&["--apply"]);
    assert!(ok, "the push waiting for a signature is not a failure: {v}");
    assert_eq!(v[0]["state"], "stood-push-waits-signature", "{v}");
    assert!(v[0]["reason"].as_str().unwrap().contains("signature"), "{v}");
    assert_eq!(x.origin_refs(), origin, "nothing was pushed");
    let stood = x.local_wip();
    assert_ne!(stood, old);
    let main = git(&x.seed, &["rev-parse", "main"]);
    assert!(x.is_ancestor(&main, &stood), "stood on the new main in the clone");
    assert!(x.dir.join("cake.lock").is_file(), "and re-iced");
    assert!(!v[0]["backups"].as_array().unwrap().is_empty(), "{v}");
    // again: not stood a second time, still waiting, still not pushed
    let work = x.work_state();
    let (ok, v) = w.json(&["--apply"]);
    assert!(ok, "{v}");
    assert_eq!(v[0]["state"], "stood-push-waits-signature", "{v}");
    assert_eq!(x.work_state(), work);
    assert_eq!(x.origin_refs(), origin);
    assert_eq!(w.calls(), "", "GitHub was not asked anything: no push was prepared");
}

/// `unattended_wip_push` is `cake watch`'s alone: `cake stand --all` reads the same targets file
/// and still leaves the declared Empathic wip waiting for the signed order.
#[test]
fn stand_all_ignores_an_unattended_wip_push_declaration() {
    let w = world(&[("empathic/r", Main::Clean)]);
    let x = &w.targets[0];
    let file = w.t.path().join("targets.toml");
    let mut s = std::fs::read_to_string(&file).unwrap();
    s += "unattended_wip_push = 'wip/bob'\n";
    std::fs::write(&file, s).unwrap();
    let origin = x.origin_refs();
    let (ok, v) = w.json(&["--apply"]);
    assert!(ok, "{v}");
    assert_eq!(v[0]["state"], "stood-push-waits-signature", "{v}");
    assert_eq!(x.origin_refs(), origin, "nothing was pushed");
    assert_eq!(w.calls(), "", "GitHub was not asked anything");
}

/// `refs/cake/stood/<wip>` is the record `cake watch`'s unattended push reads: `cake stand --all`
/// stands and re-ices the wip (its entry has a plan.toml) and still records nothing there.
#[test]
fn stand_all_records_no_stood_ref() {
    let w = world(&[("o/r", Main::Clean)]);
    let x = &w.targets[0];
    let old = x.local_wip();
    let (ok, v) = w.json(&["--apply"]);
    assert!(ok, "{v}");
    assert_ne!(x.local_wip(), old, "stood: {v}");
    assert!(x.dir.join("cake.lock").is_file(), "and re-iced: {v}");
    assert_eq!(
        git(&x.work, &["for-each-ref", "refs/cake/stood/"]),
        "",
        "no stood record"
    );
}

#[test]
fn a_flag_of_the_one_wip_stand_is_refused_with_all() {
    let w = world(&[("o/r", Main::Clean)]);
    let x = &w.targets[0];
    let origin = x.origin_refs();
    for f in ["--push", "--flatten", "--fetch"] {
        let o = w.cake(&[f, "--apply"]);
        assert!(!o.status.success());
        assert!(text(&o).contains("is not taken with it"), "{f}: {}", text(&o));
    }
    assert_eq!(x.origin_refs(), origin);
}
