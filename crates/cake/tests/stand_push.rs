//! `cake stand --push`: the stood wip is pushed with a lease on the commit origin held, which a
//! backup keeps; a moved origin, an Empathic repository and a trunk are refused with nothing sent.
//! Every test builds throwaway repos in a temp dir: a bare `origin.git`, a `seed` clone that plays
//! everyone else, a `work` clone that is the owner's checkout, and a fake gh that answers the one
//! read cake makes (the repository's default branch, from the file `default`, and the name GitHub
//! gives it, from the file `full_name`).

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

fn commit(d: &Path, f: &str, text: &str, msg: &str) -> String {
    std::fs::write(d.join(f), text).unwrap();
    git(d, &["add", f]);
    git(d, &["commit", "-q", "-m", msg]);
    git(d, &["rev-parse", "HEAD"])
}

struct W {
    t: tempfile::TempDir,
    origin: PathBuf,
    seed: PathBuf,
    work: PathBuf,
    gh: PathBuf,
    /// what `cake stand --apply --json` printed
    stand: Value,
}

/// origin: main = base; wip/bob = base + two commits, pushed. `work` is a clone on wip/bob. Then
/// main moves (a new file and the wip's first commit, landed), and `work` runs
/// `cake stand --apply`: the local wip is the stood one, origin still has the old one, and a
/// backup keeps it.
fn stood() -> W {
    let t = tempfile::tempdir().unwrap();
    let origin = t.path().join("origin.git");
    let seed = t.path().join("seed");
    let work = t.path().join("work");
    git(
        t.path(),
        &["init", "-q", "--bare", "-b", "main", origin.to_str().unwrap()],
    );
    git(t.path(), &["init", "-q", "-b", "main", seed.to_str().unwrap()]);
    git(&seed, &["remote", "add", "origin", origin.to_str().unwrap()]);
    commit(&seed, "a.txt", "a\n", "base a");
    commit(&seed, "b.txt", "b\n", "base b");
    git(&seed, &["push", "-q", "origin", "main"]);
    git(&seed, &["checkout", "-q", "-b", "wip/bob"]);
    let w1 = commit(&seed, "a.txt", "a\nwip a\n", "wip: a");
    commit(&seed, "b.txt", "b\nwip b\n", "wip: b");
    git(&seed, &["push", "-q", "origin", "wip/bob"]);
    git(
        t.path(),
        &["clone", "-q", origin.to_str().unwrap(), work.to_str().unwrap()],
    );
    git(&work, &["checkout", "-q", "wip/bob"]);
    git(&seed, &["checkout", "-q", "main"]);
    commit(&seed, "d.txt", "d\n", "main: d");
    git(&seed, &["cherry-pick", &w1]);
    git(&seed, &["push", "-q", "origin", "main"]);
    git(&work, &["fetch", "-q", "origin"]);
    let gh = t.path().join("gh");
    std::fs::write(t.path().join("default"), "main").unwrap();
    std::fs::write(t.path().join("full_name"), "o/r").unwrap();
    std::fs::write(
        &gh,
        format!(
            "#!/bin/sh\necho \"gh $*\" >> '{root}/calls.log'\ncat > /dev/null\ncase \"$*\" in\n\
             *\\ repos/*\\ -i) printf 'HTTP/2.0 200 OK\\n\\n{{\"default_branch\":\"%s\",\"full_name\":\"%s\"}}' \"$(cat '{root}/default')\" \"$(cat '{root}/full_name')\" ;;\n\
             *) printf 'HTTP/2.0 404 Not Found\\n\\n{{}}' ;;\n\
             esac\n",
            root = t.path().display()
        ),
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut w = W {
        t,
        origin,
        seed,
        work,
        gh,
        stand: Value::Null,
    };
    let o = w.cake(&["stand", "--apply", "--now", "1795953600", "--json"]);
    assert!(o.status.success(), "{}", text(&o));
    w.stand = serde_json::from_slice(&o.stdout).unwrap();
    w
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

impl W {
    fn cake(&self, a: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_cake"))
            .current_dir(&self.work)
            .args(a)
            .args(["--repo", "."])
            .env("CAKE_GH", &self.gh)
            .envs(ENV)
            .output()
            .unwrap()
    }
    fn push(&self, more: &[&str]) -> Output {
        let mut a = vec!["stand", "--push", "--json"];
        a.extend(more);
        self.cake(&a)
    }
    fn pushed(&self, more: &[&str]) -> Value {
        let o = self.push(more);
        assert!(o.status.success(), "{}", text(&o));
        serde_json::from_slice(&o.stdout).unwrap()
    }
    fn origin_wip(&self) -> String {
        git(&self.origin, &["rev-parse", "refs/heads/wip/bob"])
    }
    fn origin_refs(&self) -> String {
        git(
            &self.origin,
            &["for-each-ref", "--format=%(refname) %(objectname)"],
        )
    }
    fn calls(&self) -> String {
        std::fs::read_to_string(self.t.path().join("calls.log")).unwrap_or_default()
    }
}

#[test]
fn the_stood_wip_is_pushed_with_a_lease_and_the_backup_stays() {
    let w = stood();
    let old = w.origin_wip();
    let local = git(&w.work, &["rev-parse", "wip/bob"]);
    assert_ne!(old, local, "the stand moved the local wip");
    let backup = git(
        &w.work,
        &[
            "for-each-ref",
            "--points-at",
            &old,
            "--format=%(refname:short)",
            "refs/heads/backup/",
        ],
    );
    assert!(backup.starts_with("backup/wip-20261129-120000"), "{backup}");

    // a dry run: everything checked, the command shown, nothing sent
    let before = w.origin_refs();
    let v = w.pushed(&["--github-repo", "o/r"]);
    assert_eq!(v["state"], "would push", "{v}");
    assert_eq!(v["origin"], old.as_str());
    assert_eq!(v["local"], local.as_str());
    let cmd = v["command"].as_str().unwrap();
    assert!(
        cmd.contains(&format!("--force-with-lease=refs/heads/wip/bob:{old}")),
        "{cmd}"
    );
    assert_eq!(
        cmd,
        format!(
            "git -c core.fsmonitor=false push -q --force-with-lease=refs/heads/wip/bob:{old} --no-recurse-submodules --no-follow-tags -- origin {local}:refs/heads/wip/bob"
        ),
        "the exact command: a lease, one branch, nothing carried with it"
    );
    assert_eq!(w.origin_refs(), before, "a dry run sends nothing");

    // --apply: the one leased push, and origin has the stood wip
    let v = w.pushed(&["--github-repo", "o/r", "--apply"]);
    assert_eq!(v["state"], "pushed", "{v}");
    assert!(
        v["command"]
            .as_str()
            .unwrap()
            .contains(&format!("--force-with-lease=refs/heads/wip/bob:{old}")),
        "{v}"
    );
    assert_eq!(w.origin_wip(), local);
    // asked of github.com, whatever GH_HOST the shell has
    assert!(
        w.calls().contains("gh api --hostname github.com -X GET repos/o/r -i"),
        "the default branch was read from github.com: {}",
        w.calls()
    );
    // the backup is still there, at origin's old commit; main did not move
    assert_eq!(git(&w.work, &["rev-parse", &backup]), old);
    assert_eq!(
        git(&w.origin, &["rev-parse", "main"]),
        git(&w.seed, &["rev-parse", "main"])
    );

    // again: nothing to push
    let v = w.pushed(&["--github-repo", "o/r", "--apply"]);
    assert_eq!(v["state"], "nothing to push", "{v}");
}

#[test]
fn the_stand_names_the_push_step_it_did_not_run() {
    let w = stood();
    let v = &w.stand;
    let nd = v["applied"]["not_done"].as_array().unwrap();
    assert!(
        nd[0]
            .as_str()
            .unwrap()
            .starts_with("git push --force-with-lease=wip/bob:"),
        "{v}"
    );
    assert!(
        nd[1]
            .as_str()
            .unwrap()
            .starts_with("cake stand --push --wip wip/bob --remote origin --github-repo"),
        "{v}"
    );
}

#[test]
fn origin_moved_is_refused_and_origin_is_unchanged() {
    let w = stood();
    // someone pushes to the wip after the stand read it
    git(&w.seed, &["checkout", "-q", "wip/bob"]);
    let theirs = commit(&w.seed, "e.txt", "e\n", "theirs");
    git(&w.seed, &["push", "-q", "origin", "wip/bob"]);
    let before = w.origin_refs();
    let local_refs = git(&w.work, &["for-each-ref"]);
    let o = w.push(&["--github-repo", "o/r", "--apply"]);
    assert!(!o.status.success());
    assert!(text(&o).contains("moved"), "{}", text(&o));
    assert!(text(&o).contains("nothing was sent"), "{}", text(&o));
    assert_eq!(w.origin_wip(), theirs);
    assert_eq!(w.origin_refs(), before);
    assert_eq!(git(&w.work, &["for-each-ref"]), local_refs);
}

#[test]
fn an_empathic_repository_is_refused_unsigned() {
    let w = stood();
    let before = w.origin_refs();
    // named by --github-repo, in any case
    for repo in ["empathic/r", "Empathic/R"] {
        let o = w.push(&["--github-repo", repo, "--apply"]);
        assert!(!o.status.success());
        assert!(text(&o).contains("Empathic"), "{}", text(&o));
        assert!(text(&o).contains("signature"), "{}", text(&o));
    }
    // or by where the remote points, whatever --github-repo says
    git(
        &w.work,
        &["remote", "set-url", "origin", "git@github.com:empathic/r.git"],
    );
    let o = w.push(&["--github-repo", "o/r", "--apply"]);
    assert!(!o.status.success());
    assert!(text(&o).contains("Empathic"), "{}", text(&o));
    assert_eq!(w.origin_refs(), before);
    assert_eq!(w.calls(), "", "refused before GitHub was asked anything");
}

#[test]
fn a_push_url_on_github_must_be_the_named_repository() {
    let w = stood();
    let before = w.origin_refs();
    git(
        &w.work,
        &["remote", "set-url", "origin", "https://github.com/someone/else.git"],
    );
    let o = w.push(&["--github-repo", "o/r", "--apply"]);
    assert!(!o.status.success());
    assert!(text(&o).contains("not to --github-repo"), "{}", text(&o));
    // a URL that mentions GitHub but names no repository is refused, not skipped
    git(&w.work, &["remote", "set-url", "origin", "https://github.com/o"]);
    let o = w.push(&["--github-repo", "o/r", "--apply"]);
    assert!(!o.status.success());
    assert!(text(&o).contains("mentions GitHub"), "{}", text(&o));
    assert_eq!(w.origin_refs(), before);
    assert_eq!(w.calls(), "", "refused before GitHub was asked anything");
}

#[test]
fn a_renamed_or_transferred_repository_is_refused() {
    let w = stood();
    let before = w.origin_refs();
    // GitHub follows an old name to wherever the repository went: its full_name says where
    for (full, says) in [
        ("empathic/r", "Empathic"),
        ("Empathic/R", "Empathic"),
        ("o/x", "renamed or transferred"),
        ("someone/r", "renamed or transferred"),
        ("", "no full_name"),
    ] {
        std::fs::write(w.t.path().join("full_name"), full).unwrap();
        let o = w.push(&["--github-repo", "o/r", "--apply"]);
        assert!(!o.status.success(), "{full}");
        assert!(text(&o).contains(says), "{full}: {}", text(&o));
        assert!(text(&o).contains("nothing was sent"), "{full}: {}", text(&o));
        assert_eq!(w.origin_refs(), before, "{full}");
    }
    // the same repository, in another case: pushed
    std::fs::write(w.t.path().join("full_name"), "O/R").unwrap();
    let v = w.pushed(&["--github-repo", "o/r", "--apply"]);
    assert_eq!(v["state"], "pushed", "{v}");
}

#[test]
fn the_remote_must_push_to_the_one_url_it_is_read_from() {
    let w = stood();
    let other = w.t.path().join("other.git");
    git(
        w.t.path(),
        &["init", "-q", "--bare", "-b", "main", other.to_str().unwrap()],
    );
    let before = w.origin_refs();
    // a pushurl elsewhere: origin is read at one place and the push would go to another
    git(
        &w.work,
        &["remote", "set-url", "--push", "origin", other.to_str().unwrap()],
    );
    let o = w.push(&["--github-repo", "o/r", "--apply"]);
    assert!(!o.status.success());
    assert!(text(&o).contains("exactly the one URL"), "{}", text(&o));
    // two push URLs, one of them the fetch URL: still refused
    git(
        &w.work,
        &["remote", "set-url", "--push", "origin", w.origin.to_str().unwrap()],
    );
    git(
        &w.work,
        &["remote", "set-url", "--add", "--push", "origin", other.to_str().unwrap()],
    );
    let o = w.push(&["--github-repo", "o/r", "--apply"]);
    assert!(!o.status.success());
    assert!(text(&o).contains("exactly the one URL"), "{}", text(&o));
    assert_eq!(w.origin_refs(), before);
    assert_eq!(git(&other, &["for-each-ref"]), "", "nothing went to the other URL");
    assert_eq!(w.calls(), "", "refused before GitHub was asked anything");
}

#[test]
fn a_push_that_races_the_lease_is_refused_by_git_and_origin_keeps_theirs() {
    let w = stood();
    // someone else's commit, on origin under another branch
    git(&w.seed, &["checkout", "-q", "-b", "theirs", "main"]);
    let theirs = commit(&w.seed, "e.txt", "e\n", "theirs");
    git(&w.seed, &["push", "-q", "origin", "theirs"]);
    // the race: after cake read origin and before git sends, origin's wip moves. A pre-push hook
    // in the working clone runs exactly then.
    let hook = w.work.join(".git/hooks/pre-push");
    std::fs::write(
        &hook,
        format!(
            "#!/bin/sh\ngit --git-dir='{}' update-ref refs/heads/wip/bob {theirs}\nexit 0\n",
            w.origin.display()
        ),
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let o = w.push(&["--github-repo", "o/r", "--apply"]);
    assert!(!o.status.success(), "{}", text(&o));
    assert!(text(&o).contains("did not accept"), "{}", text(&o));
    assert!(text(&o).contains("git said"), "{}", text(&o));
    assert_eq!(w.origin_wip(), theirs, "origin keeps the commit pushed in the race");
}

#[test]
fn a_trunk_is_never_pushed() {
    let w = stood();
    let before = w.origin_refs();
    // GitHub says the wip is the default branch: it is a trunk
    std::fs::write(w.t.path().join("default"), "wip/bob").unwrap();
    let o = w.push(&["--github-repo", "o/r", "--apply"]);
    assert!(!o.status.success());
    assert!(text(&o).contains("is a trunk"), "{}", text(&o));
    // GitHub's default branch unread: nothing is sent
    std::fs::write(w.t.path().join("default"), "").unwrap();
    let o = w.push(&["--github-repo", "o/r", "--apply"]);
    assert!(!o.status.success());
    assert!(text(&o).contains("default branch"), "{}", text(&o));
    // a branch that is not a wip is never pushed this way
    std::fs::write(w.t.path().join("default"), "main").unwrap();
    for b in ["main", "master", "cake/one"] {
        let o = w.push(&["--github-repo", "o/r", "--wip", b, "--apply"]);
        assert!(!o.status.success());
        assert!(text(&o).contains("not a wip branch"), "{b}: {}", text(&o));
    }
    assert_eq!(w.origin_refs(), before);
}

#[test]
fn without_a_backup_or_a_remote_wip_nothing_is_pushed() {
    let w = stood();
    // a wip origin does not have: the first push is the owner's
    git(&w.work, &["branch", "wip/new"]);
    let before = w.origin_refs();
    let o = w.push(&["--github-repo", "o/r", "--wip", "wip/new", "--apply"]);
    assert!(!o.status.success());
    assert!(text(&o).contains("first push"), "{}", text(&o));
    // origin's commit kept on no backup: refused
    for b in git(
        &w.work,
        &["for-each-ref", "--format=%(refname)", "refs/heads/backup/"],
    )
    .lines()
    {
        // moved aside, not deleted: the test's own refs, outside refs/heads/backup/
        let name = b.replacen("refs/heads/backup/", "refs/kept/", 1);
        git(&w.work, &["update-ref", &name, b]);
        git(&w.work, &["update-ref", "-d", b]);
    }
    let o = w.push(&["--github-repo", "o/r", "--apply"]);
    assert!(!o.status.success());
    assert!(text(&o).contains("no backup/wip-"), "{}", text(&o));
    assert_eq!(w.origin_refs(), before);
}

#[test]
fn a_flag_of_the_stand_itself_is_refused_with_push() {
    let w = stood();
    let before = w.origin_refs();
    for f in ["--fetch", "--flatten", "--restack"] {
        let o = w.push(&["--github-repo", "o/r", f, "--apply"]);
        assert!(!o.status.success());
        assert!(text(&o).contains("belongs to the stand"), "{f}: {}", text(&o));
    }
    let o = w.push(&["--apply"]);
    assert!(!o.status.success());
    assert!(text(&o).contains("needs --github-repo"), "{}", text(&o));
    assert_eq!(w.origin_refs(), before);
}
