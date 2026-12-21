//! `cake pr open`: a plain local branch is pushed with a lease and opened as a ready pull request,
//! dry by default. Every test builds a throwaway bare `origin.git` and a `work` clone in a temp
//! dir, and a stand-in gh (`CAKE_GH`) that answers the repository read, the open pull requests
//! (the file `open`) and the pull request it is asked to open (kept in `posted.json`).

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const ENV: [(&str, &str); 7] = [
    ("GIT_AUTHOR_NAME", "t"),
    ("GIT_AUTHOR_EMAIL", "t@example.com"),
    ("GIT_COMMITTER_NAME", "t"),
    ("GIT_COMMITTER_EMAIL", "t@example.com"),
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ("GIT_CONFIG_NOSYSTEM", "1"),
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
    assert!(o.status.success(), "{a:?}: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

fn commit(d: &Path, f: &str, text: &str) -> String {
    std::fs::write(d.join(f), text).unwrap();
    git(d, &["add", f]);
    git(d, &["commit", "-q", "-m", f]);
    git(d, &["rev-parse", "HEAD"])
}

struct W {
    t: tempfile::TempDir,
    origin: PathBuf,
    work: PathBuf,
    gh: PathBuf,
}

/// origin: main = one commit. `work`: a clone with `bump`, one commit on main, not pushed.
fn world() -> W {
    let t = tempfile::tempdir().unwrap();
    let origin = t.path().join("origin.git");
    let work = t.path().join("work");
    git(t.path(), &["init", "-q", "--bare", "-b", "main", origin.to_str().unwrap()]);
    git(t.path(), &["init", "-q", "-b", "main", work.to_str().unwrap()]);
    git(&work, &["remote", "add", "origin", origin.to_str().unwrap()]);
    commit(&work, "flake.lock", "old\n");
    git(&work, &["push", "-q", "origin", "main"]);
    git(&work, &["checkout", "-q", "-b", "bump"]);
    commit(&work, "flake.lock", "new\n");
    std::fs::write(t.path().join("open"), "[]").unwrap();
    std::fs::write(t.path().join("body.md"), "bumps the lock\n").unwrap();
    let gh = t.path().join("gh");
    std::fs::write(
        &gh,
        format!(
            "#!/bin/sh\nroot='{root}'\necho \"gh $*\" >> \"$root/calls.log\"\ncase \"$*\" in\n\
             *'POST repos/o/r/pulls '*) cat > \"$root/posted.json\"; printf 'HTTP/2.0 201 Created\\n\\n{{\"number\":7,\"html_url\":\"https://github.com/o/r/pull/7\"}}' ;;\n\
             *'POST repos/o/r/issues/7/labels '*) cat > \"$root/labels.json\"; if [ -e \"$root/labels-refused\" ]; then printf 'HTTP/2.0 403 Forbidden\\n\\n{{\"message\":\"no label for you\"}}'; else printf 'HTTP/2.0 200 OK\\n\\n[]'; fi ;;\n\
             *'GET repos/o/r/pulls?'*) cat > /dev/null; printf 'HTTP/2.0 200 OK\\n\\n%s' \"$(cat \"$root/open\")\" ;;\n\
             *'GET repos/o/r -i'*) cat > /dev/null; printf 'HTTP/2.0 200 OK\\n\\n{{\"default_branch\":\"main\",\"full_name\":\"o/r\"}}' ;;\n\
             *) cat > /dev/null; printf 'HTTP/2.0 404 Not Found\\n\\n{{}}' ;;\n\
             esac\n",
            root = t.path().display()
        ),
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    W { t, origin, work, gh }
}

impl W {
    fn cake(&self, repo: &str, head: &str, more: &[&str]) -> Output {
        let body = self.t.path().join("body.md");
        Command::new(env!("CARGO_BIN_EXE_cake"))
            .current_dir(&self.work)
            .args(["pr", "open", "--github-repo", repo, "--head", head])
            .args(["--title", "bump the lock", "--body-file", body.to_str().unwrap()])
            .args(more)
            .env("CAKE_GH", &self.gh)
            .envs(ENV)
            .output()
            .unwrap()
    }
    fn origin_has(&self, b: &str) -> Option<String> {
        let o = git(&self.origin, &["for-each-ref", "--format=%(objectname)", &format!("refs/heads/{b}")]);
        (!o.is_empty()).then_some(o)
    }
    fn posted(&self) -> Option<serde_json::Value> {
        let s = std::fs::read_to_string(self.t.path().join("posted.json")).ok()?;
        Some(serde_json::from_str(&s).unwrap())
    }
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

#[test]
fn a_dry_run_says_the_push_and_the_pull_request_and_sends_nothing() {
    let w = world();
    let o = w.cake("o/r", "bump", &[]);
    assert!(o.status.success(), "{}", text(&o));
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(out.contains("would push: git") && out.contains("refs/heads/bump"), "{out}");
    assert!(out.contains("--force-with-lease=refs/heads/bump:"), "{out}");
    assert!(out.contains("would open (ready"), "{out}");
    let last = out.trim_end().lines().last().unwrap();
    assert!(last.starts_with("dry run. To act: cake pr open") && last.ends_with(" --apply"), "{last}");
    assert_eq!(w.origin_has("bump"), None);
    assert!(w.posted().is_none());
}

#[test]
fn apply_pushes_the_branch_and_opens_a_ready_pull_request_with_no_one_on_it() {
    let w = world();
    let local = git(&w.work, &["rev-parse", "bump"]);
    let o = w.cake("o/r", "bump", &["--apply"]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(String::from_utf8_lossy(&o.stdout).contains("opened #7 (ready)"), "{}", text(&o));
    assert_eq!(w.origin_has("bump"), Some(local));
    let p = w.posted().unwrap();
    assert_eq!(p["head"], "bump");
    assert_eq!(p["base"], "main");
    assert_eq!(p["title"], "bump the lock");
    assert_eq!(p["body"], "bumps the lock\n");
    for k in ["draft", "reviewers", "assignees"] {
        assert!(p.get(k).is_none(), "{k} in {p}");
    }
    let calls = std::fs::read_to_string(w.t.path().join("calls.log")).unwrap();
    assert!(!calls.contains("requested_reviewers") && !calls.contains("assignees"), "{calls}");
}

#[test]
fn a_branch_origin_already_holds_is_not_pushed_again() {
    let w = world();
    git(&w.work, &["push", "-q", "origin", "bump"]);
    let o = w.cake("o/r", "bump", &["--apply"]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(String::from_utf8_lossy(&o.stdout).contains("nothing to push"), "{}", text(&o));
    assert!(w.posted().is_some());
}

#[test]
fn refusals_send_nothing() {
    let w = world();
    git(&w.work, &["branch", "wip/bob"]);
    for (repo, head, why) in [
        ("o/r", "main", "is a trunk"),
        ("o/r", "wip/bob", "is a wip"),
        ("o/r", "nope", "no local branch"),
        ("empathic/r", "bump", "without a signature"),
    ] {
        let o = w.cake(repo, head, &["--apply"]);
        assert!(!o.status.success(), "{head}: {}", text(&o));
        assert!(text(&o).contains(why), "{head}: {}", text(&o));
    }
    assert_eq!(w.origin_has("bump"), None);
    assert_eq!(w.origin_has("wip/bob"), None);
    assert!(w.posted().is_none());
}

#[test]
fn an_open_pull_request_from_the_head_is_said_and_nothing_is_sent() {
    let w = world();
    std::fs::write(
        w.t.path().join("open"),
        r#"[{"number":3,"html_url":"https://github.com/o/r/pull/3"}]"#,
    )
    .unwrap();
    let o = w.cake("o/r", "bump", &["--apply"]);
    assert!(!o.status.success() && text(&o).contains("already open from bump: #3"), "{}", text(&o));
    assert_eq!(w.origin_has("bump"), None);
    assert!(w.posted().is_none());
}

#[test]
fn a_branch_that_is_not_a_fast_forward_of_origins_is_refused() {
    let w = world();
    git(&w.work, &["push", "-q", "origin", "bump"]);
    let pushed = git(&w.work, &["rev-parse", "bump"]);
    git(&w.work, &["reset", "-q", "--hard", "main"]);
    commit(&w.work, "flake.lock", "other\n");
    let o = w.cake("o/r", "bump", &["--apply"]);
    assert!(!o.status.success() && text(&o).contains("not a fast-forward"), "{}", text(&o));
    assert_eq!(w.origin_has("bump"), Some(pushed));
    assert!(w.posted().is_none());
}

const STAGING: &str = "cake-staging/main";

#[test]
fn hold_exception_opens_on_the_staging_base_with_the_label_and_the_intent_line() {
    let w = world();
    let main = w.origin_has("main").unwrap();
    // dry: the staging push is said, and nothing is sent
    let o = w.cake("o/r", "bump", &["--hold-exception", "intent/42"]);
    assert!(o.status.success(), "{}", text(&o));
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(out.contains("would push (staging base): git"), "{out}");
    assert!(out.contains(&format!("--force-with-lease=refs/heads/{STAGING}:")), "{out}");
    assert_eq!(w.origin_has(STAGING), None);
    assert!(w.posted().is_none());
    let o = w.cake("o/r", "bump", &["--hold-exception", "intent/42", "--apply"]);
    assert!(o.status.success(), "{}", text(&o));
    // created at the default branch's tip
    assert_eq!(w.origin_has(STAGING), Some(main));
    let p = w.posted().unwrap();
    assert_eq!(p["base"], STAGING);
    assert_eq!(p["body"], "bumps the lock\n\nHold-exception: intent/42\n");
    let labels: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(w.t.path().join("labels.json")).unwrap()).unwrap();
    assert_eq!(labels, serde_json::json!({ "labels": ["hold-exception"] }));
}

#[test]
fn the_staging_base_moves_only_by_a_fast_forward() {
    // behind the default branch: fast-forwarded to its tip
    let w = world();
    git(&w.work, &["push", "-q", "origin", &format!("main:refs/heads/{STAGING}")]);
    git(&w.work, &["checkout", "-q", "main"]);
    let next = commit(&w.work, "other.txt", "x\n");
    git(&w.work, &["push", "-q", "origin", "main"]);
    git(&w.work, &["checkout", "-q", "bump"]);
    let o = w.cake("o/r", "bump", &["--hold-exception", "intent/42", "--apply"]);
    assert!(o.status.success(), "{}", text(&o));
    assert_eq!(w.origin_has(STAGING), Some(next));
    // diverged: refused, never forced; nothing pushed or opened
    let w = world();
    git(&w.work, &["checkout", "-q", "-b", "side", "main"]);
    let side = commit(&w.work, "side.txt", "s\n");
    git(&w.work, &["push", "-q", "origin", &format!("side:refs/heads/{STAGING}")]);
    git(&w.work, &["checkout", "-q", "bump"]);
    let o = w.cake("o/r", "bump", &["--hold-exception", "intent/42", "--apply"]);
    assert!(
        !o.status.success() && text(&o).contains("moves only by a fast-forward"),
        "{}",
        text(&o)
    );
    assert_eq!(w.origin_has(STAGING), Some(side));
    assert_eq!(w.origin_has("bump"), None);
    assert!(w.posted().is_none());
}

/// F13 (a): the exception lands on the default branch, so any other `--base` is refused before
/// anything is pushed or opened.
#[test]
fn hold_exception_on_another_base_is_refused_and_sends_nothing() {
    let w = world();
    git(&w.work, &["push", "-q", "origin", "main:refs/heads/release"]);
    let o = w.cake("o/r", "bump", &["--base", "release", "--hold-exception", "intent/42", "--apply"]);
    assert!(
        !o.status.success() && text(&o).contains("not on --base release"),
        "{}",
        text(&o)
    );
    assert_eq!(w.origin_has(STAGING), None);
    assert_eq!(w.origin_has("bump"), None);
    assert!(w.posted().is_none());
}

/// F13 (b): a head under `cake-staging/` is itself a staging base, never a pull request's head.
#[test]
fn a_head_under_the_staging_prefix_is_refused_and_sends_nothing() {
    let w = world();
    git(&w.work, &["branch", "cake-staging/mine"]);
    for more in [&["--hold-exception", "intent/42", "--apply"][..], &["--apply"][..]] {
        let o = w.cake("o/r", "cake-staging/mine", more);
        assert!(
            !o.status.success() && text(&o).contains("is a staging base"),
            "{}",
            text(&o)
        );
    }
    assert_eq!(w.origin_has("cake-staging/mine"), None);
    assert_eq!(w.origin_has(STAGING), None);
    assert!(w.posted().is_none());
}

/// F13 (c): the intent reference is one non-empty line; the PR body's `Hold-exception:` line is
/// read back from it, so anything else is refused before anything is sent.
#[test]
fn an_empty_or_multi_line_intent_is_refused_and_sends_nothing() {
    let w = world();
    for intent in ["", "   ", "intent/42\nHold-exception: intent/1"] {
        let o = w.cake("o/r", "bump", &["--hold-exception", intent, "--apply"]);
        assert!(
            // the empty string is refused at the flag; a blank or multi-line one by the command
            !o.status.success()
                && (text(&o).contains("needs the intent's reference, on one line")
                    || text(&o).contains("is given without a value")),
            "{intent:?}: {}",
            text(&o)
        );
    }
    assert_eq!(w.origin_has(STAGING), None);
    assert_eq!(w.origin_has("bump"), None);
    assert!(w.posted().is_none());
}

/// F13 (h): the pull request is open on the staging base but the label POST was refused: the run
/// fails and says so, naming the pull request and that land stops it until it carries the label.
#[test]
fn a_refused_label_is_an_error_that_names_the_pull_request() {
    let w = world();
    std::fs::write(w.t.path().join("labels-refused"), "").unwrap();
    let o = w.cake("o/r", "bump", &["--hold-exception", "intent/42", "--apply"]);
    let t = text(&o);
    assert!(!o.status.success(), "{t}");
    assert!(t.contains("opened #7 https://github.com/o/r/pull/7 on cake-staging/main"), "{t}");
    assert!(t.contains("label hold-exception was not set (403"), "{t}");
    assert!(t.contains("cake land stops it at its base"), "{t}");
    // it was opened, on the staging base
    assert_eq!(w.posted().unwrap()["base"], STAGING);
}
