//! `cake pr push <branch>`: `cake pr open`'s push alone, plain (no force, no lease), from a sealed
//! scratch repository, read back after, dry by default. Every test builds a throwaway bare
//! `origin.git` and a `work` clone in a temp dir, a stand-in gh (`CAKE_GH`) that answers the
//! repository read (its default branch from the file `default`), the open pull requests and the
//! pull request it is asked to open (kept in `posted.json`), and sends the sealed push to origin
//! (`CAKE_LAND_REMOTE`).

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

/// Write an executable script, then run it once until it is no longer busy being written
/// (ETXTBSY), as tests/seal_push.rs does.
fn script(path: &Path, text: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    for _ in 0..200 {
        match Command::new(path).output() {
            Err(e) if e.raw_os_error() == Some(26) => {
                std::thread::sleep(std::time::Duration::from_millis(10))
            }
            _ => break,
        }
    }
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
    std::fs::write(t.path().join("default"), "main").unwrap();
    std::fs::write(t.path().join("body.md"), "bumps the lock\n").unwrap();
    std::fs::write(t.path().join("open-head"), "HTTP/2.0 200 OK").unwrap();
    std::fs::write(
        t.path().join("made"),
        r#"{"number":7,"html_url":"https://github.com/o/r/pull/7"}"#,
    )
    .unwrap();
    let gh = t.path().join("gh");
    script(
        &gh,
        &format!(
            "#!/bin/sh\nroot='{root}'\necho \"gh $*\" >> \"$root/calls.log\"\ncase \"$*\" in\n\
             *'POST repos/o/r/pulls '*) cat > \"$root/posted.json\"; printf 'HTTP/2.0 201 Created\\n\\n%s' \"$(cat \"$root/made\")\" ;;\n\
             *'GET repos/o/r/pulls?'*) cat > /dev/null; printf '%s\\n\\n%s' \"$(cat \"$root/open-head\")\" \"$(cat \"$root/open\")\" ;;\n\
             *'GET repos/o/r -i'*) cat > /dev/null; printf 'HTTP/2.0 200 OK\\n\\n{{\"default_branch\":\"%s\",\"full_name\":\"o/r\"}}' \"$(cat \"$root/default\")\" ;;\n\
             *) cat > /dev/null; printf 'HTTP/2.0 404 Not Found\\n\\n{{}}' ;;\n\
             esac\n",
            root = t.path().display()
        ),
    );
    // the run `script` makes to wait out ETXTBSY logs a call: start the log empty
    let _ = std::fs::remove_file(t.path().join("calls.log"));
    W { t, origin, work, gh }
}

impl W {
    /// `cake pr push <head> --github-repo <repo> <more>`.
    fn push(&self, repo: &str, head: &str, more: &[&str]) -> Output {
        self.push_with_path(repo, head, more, None)
    }

    fn push_with_path(&self, repo: &str, head: &str, more: &[&str], path: Option<&str>) -> Output {
        let mut c = Command::new(env!("CARGO_BIN_EXE_cake"));
        c.current_dir(&self.work)
            .args(["pr", "push", head, "--github-repo", repo])
            .args(more)
            .env("CAKE_GH", &self.gh)
            .env("CAKE_LAND_REMOTE", &self.origin)
            .envs(ENV);
        if let Some(p) = path {
            c.env("PATH", p);
        }
        c.output().unwrap()
    }

    /// `cake pr open --github-repo <repo> --head <head> ... <more>`.
    fn open_with_path(&self, head: &str, more: &[&str], path: Option<&str>) -> Output {
        let body = self.t.path().join("body.md");
        let mut c = Command::new(env!("CARGO_BIN_EXE_cake"));
        c.current_dir(&self.work)
            .args(["pr", "open", "--github-repo", "o/r", "--head", head])
            .args(["--title", "bump the lock", "--body-file", body.to_str().unwrap()])
            .args(more)
            .env("CAKE_GH", &self.gh)
            .env("CAKE_LAND_REMOTE", &self.origin)
            .envs(ENV);
        if let Some(p) = path {
            c.env("PATH", p);
        }
        c.output().unwrap()
    }

    fn origin_has(&self, b: &str) -> Option<String> {
        let o = git(&self.origin, &["for-each-ref", "--format=%(objectname)", &format!("refs/heads/{b}")]);
        (!o.is_empty()).then_some(o)
    }

    /// Every ref origin holds, with its commit: what a refusal must leave as it was.
    fn origin_refs(&self) -> String {
        git(&self.origin, &["for-each-ref", "--format=%(refname) %(objectname)"])
    }

    fn posted(&self) -> bool {
        self.t.path().join("posted.json").exists()
    }

    /// A git first on PATH that runs the real one and, after a push that succeeded, moves
    /// origin's `bump` back to `to`: the remote no longer holds what was pushed when cake reads it
    /// back. Returns the PATH to run cake with.
    fn moved_after_push(&self, to: &str) -> String {
        let real = Command::new("sh").args(["-c", "command -v git"]).output().unwrap();
        let real = String::from_utf8_lossy(&real.stdout).trim().to_string();
        assert!(real.starts_with('/'), "git on PATH: {real:?}");
        let bin = self.t.path().join("fake-bin");
        std::fs::create_dir_all(&bin).unwrap();
        script(
            &bin.join("git"),
            &format!(
                "#!/bin/sh\n'{real}' \"$@\"\nrc=$?\nif [ $rc = 0 ]; then\n  for a in \"$@\"; do\n    if [ \"$a\" = push ]; then '{real}' -C '{origin}' update-ref refs/heads/bump {to}; fi\n  done\nfi\nexit $rc\n",
                origin = self.origin.display()
            ),
        );
        format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default())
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
fn a_dry_run_says_the_plain_push_and_sends_nothing() {
    let w = world();
    let o = w.push("o/r", "bump", &[]);
    assert!(o.status.success(), "{}", text(&o));
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(out.contains("would push: git"), "{out}");
    assert!(out.contains("refs/cake/out:refs/heads/bump"), "{out}");
    assert!(!out.contains("force") && !out.contains("lease"), "{out}");
    assert!(!out.contains("+refs/"), "{out}");
    let last = out.trim_end().lines().last().unwrap();
    assert!(last.starts_with("dry run. To act: cake pr push bump") && last.ends_with(" --apply"), "{last}");
    assert_eq!(w.origin_has("bump"), None);
    assert!(!w.posted());
}

#[test]
fn a_new_branch_is_pushed_and_reads_back_the_local_commit() {
    let w = world();
    let local = git(&w.work, &["rev-parse", "bump"]);
    let o = w.push("o/r", "bump", &["--apply"]);
    assert!(o.status.success(), "{}", text(&o));
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(out.contains("pushed: git") && !out.contains("force") && !out.contains("lease"), "{out}");
    assert_eq!(w.origin_has("bump"), Some(local));
    // a push opens no pull request
    assert!(!w.posted());
}

#[test]
fn a_fast_forward_is_pushed_and_reads_back_the_local_commit() {
    let w = world();
    git(&w.work, &["push", "-q", "origin", "bump"]);
    let local = commit(&w.work, "flake.lock", "newer\n");
    let o = w.push("o/r", "bump", &["--apply"]);
    assert!(o.status.success(), "{}", text(&o));
    assert_eq!(w.origin_has("bump"), Some(local));
}

#[test]
fn origin_already_at_the_commit_sends_nothing() {
    let w = world();
    git(&w.work, &["push", "-q", "origin", "bump"]);
    let before = w.origin_refs();
    let o = w.push("o/r", "bump", &["--apply"]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(String::from_utf8_lossy(&o.stdout).contains("nothing to push"), "{}", text(&o));
    assert_eq!(w.origin_refs(), before);
}

#[test]
fn a_branch_that_is_not_a_fast_forward_of_origins_is_refused_and_origin_is_unmoved() {
    let w = world();
    git(&w.work, &["push", "-q", "origin", "bump"]);
    let pushed = git(&w.work, &["rev-parse", "bump"]);
    git(&w.work, &["reset", "-q", "--hard", "main"]);
    commit(&w.work, "flake.lock", "other\n");
    let before = w.origin_refs();
    let o = w.push("o/r", "bump", &["--apply"]);
    assert!(!o.status.success() && text(&o).contains("not a fast-forward"), "{}", text(&o));
    assert!(text(&o).contains("nothing was sent"), "{}", text(&o));
    assert_eq!(w.origin_has("bump"), Some(pushed));
    assert_eq!(w.origin_refs(), before);
}

#[test]
fn a_trunk_is_refused_main_the_base_and_githubs_default() {
    let w = world();
    std::fs::write(w.t.path().join("default"), "release").unwrap();
    git(&w.work, &["branch", "release"]);
    git(&w.work, &["branch", "dev"]);
    let before = w.origin_refs();
    for (head, base) in [("main", "main"), ("dev", "dev"), ("release", "main")] {
        let o = w.push("o/r", head, &["--base", base, "--apply"]);
        assert!(!o.status.success(), "{head}: {}", text(&o));
        assert!(text(&o).contains("is a trunk"), "{head}: {}", text(&o));
    }
    assert_eq!(w.origin_refs(), before);
}

#[test]
fn a_wip_is_refused() {
    let w = world();
    git(&w.work, &["branch", "wip/bob"]);
    let o = w.push("o/r", "wip/bob", &["--apply"]);
    assert!(!o.status.success() && text(&o).contains("is a wip"), "{}", text(&o));
    assert_eq!(w.origin_has("wip/bob"), None);
}

#[test]
fn a_refspec_or_a_lease_smuggled_through_the_branch_is_refused_and_nothing_is_sent() {
    let w = world();
    let before = w.origin_refs();
    for head in ["+feature", "feature:refs/heads/main", "--force-with-lease=x", "feature --force", "+bump"] {
        let o = w.push("o/r", head, &["--apply"]);
        assert!(!o.status.success(), "{head}: {}", text(&o));
        assert!(text(&o).contains("is not a branch name"), "{head}: {}", text(&o));
        assert!(text(&o).contains("nothing was sent"), "{head}: {}", text(&o));
    }
    assert_eq!(w.origin_refs(), before);
    assert!(!w.posted());
}

#[test]
fn a_flag_or_refspec_given_beside_the_branch_is_refused_and_nothing_is_sent() {
    let w = world();
    let before = w.origin_refs();
    for more in [["--force", "--apply"], ["--force-with-lease=x", "--apply"], ["+main", "--apply"]] {
        let o = w.push("o/r", "bump", &more);
        assert!(!o.status.success(), "{more:?}: {}", text(&o));
        assert!(text(&o).contains("unknown argument"), "{more:?}: {}", text(&o));
    }
    assert_eq!(w.origin_refs(), before);
    assert_eq!(w.origin_has("bump"), None);
}

#[test]
fn a_remote_that_does_not_hold_the_commit_after_the_push_is_a_named_error() {
    let w = world();
    let main = git(&w.work, &["rev-parse", "main"]);
    let local = git(&w.work, &["rev-parse", "bump"]);
    let path = w.moved_after_push(&main);
    let o = w.push_with_path("o/r", "bump", &["--apply"], Some(&path));
    assert!(!o.status.success(), "{}", text(&o));
    let want = format!("pr push: origin holds {main} on bump after the push, not {local}; no pull request was opened");
    assert!(text(&o).contains(&want), "{}", text(&o));
    assert_eq!(w.origin_has("bump"), Some(main));
}

#[test]
fn pr_open_stops_at_a_read_back_mismatch_and_never_opens() {
    let w = world();
    let main = git(&w.work, &["rev-parse", "main"]);
    let path = w.moved_after_push(&main);
    let o = w.open_with_path("bump", &["--apply"], Some(&path));
    assert!(!o.status.success(), "{}", text(&o));
    assert!(text(&o).contains("after the push, not"), "{}", text(&o));
    assert!(!w.posted());
    let calls = std::fs::read_to_string(w.t.path().join("calls.log")).unwrap_or_default();
    assert!(!calls.contains("POST"), "{calls}");
}

#[test]
fn pr_open_apply_on_a_new_branch_pushes_with_no_force_or_lease_and_the_same_body() {
    let w = world();
    let local = git(&w.work, &["rev-parse", "bump"]);
    let o = w.open_with_path("bump", &["--apply"], None);
    assert!(o.status.success(), "{}", text(&o));
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(out.contains("pushed: git") && !out.contains("force") && !out.contains("lease"), "{out}");
    assert_eq!(w.origin_has("bump"), Some(local));
    let p: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(w.t.path().join("posted.json")).unwrap()).unwrap();
    assert_eq!(
        p,
        serde_json::json!({"head": "bump", "base": "main", "title": "bump the lock", "body": "bumps the lock\n"})
    );
}

#[test]
fn an_apply_in_a_flags_value_or_a_flag_given_twice_sends_nothing() {
    let w = world();
    let before = w.origin_refs();
    for more in [
        &["--base", "--apply"][..],
        &["--repo", "--apply"],
        &["--remote", "--apply"],
        &["--github", "--apply"],
        &["--apply", "--apply"],
        &["--base", "main", "--base", "main", "--apply"],
    ] {
        let o = w.push("o/r", "bump", more);
        assert!(!o.status.success(), "{more:?}: {}", text(&o));
        assert!(text(&o).contains("nothing was"), "{more:?}: {}", text(&o));
    }
    assert_eq!(w.origin_refs(), before);
    assert_eq!(w.origin_has("bump"), None);
}

#[test]
fn a_plus_anywhere_in_the_branch_is_refused_and_nothing_is_sent() {
    let w = world();
    git(&w.work, &["branch", "fea+ture", "bump"]);
    let before = w.origin_refs();
    let o = w.push("o/r", "fea+ture", &["--apply"]);
    assert!(!o.status.success(), "{}", text(&o));
    assert!(text(&o).contains("holds a `+`"), "{}", text(&o));
    let o = w.open_with_path("fea+ture", &["--apply"], None);
    assert!(!o.status.success(), "{}", text(&o));
    assert!(text(&o).contains("holds a `+`"), "{}", text(&o));
    assert_eq!(w.origin_refs(), before);
    assert!(!w.posted());
}

#[test]
fn a_head_or_base_given_as_a_full_ref_name_is_refused_and_nothing_is_sent() {
    let w = world();
    // a branch named `refs/heads/feature` is stored as refs/heads/refs/heads/feature: reading it
    // by the name given and pushing it by its short name would be two refs
    git(&w.work, &["branch", "refs/heads/feature", "bump"]);
    git(&w.work, &["branch", "feature", "bump"]);
    let before = w.origin_refs();
    for head in ["refs/heads/feature", "refs/heads/bump"] {
        let o = w.push("o/r", head, &["--apply"]);
        assert!(!o.status.success(), "{}", text(&o));
        assert!(text(&o).contains("is a full ref name"), "{}", text(&o));
        let o = w.open_with_path(head, &["--apply"], None);
        assert!(!o.status.success(), "{}", text(&o));
        assert!(text(&o).contains("is a full ref name"), "{}", text(&o));
    }
    let o = w.open_with_path("feature", &["--base", "refs/heads/main", "--apply"], None);
    assert!(!o.status.success(), "{}", text(&o));
    assert!(text(&o).contains("is a full ref name"), "{}", text(&o));
    assert_eq!(w.origin_refs(), before);
    assert_eq!(w.origin_has("feature"), None);
    assert!(!w.posted());
}

#[test]
fn a_default_branch_that_is_no_branch_name_sends_nothing() {
    let w = world();
    for bad in ["ma in", "a..b", "-x", "main:x", "x.lock"] {
        std::fs::write(w.t.path().join("default"), bad).unwrap();
        let o = w.push("o/r", "bump", &["--apply"]);
        assert!(!o.status.success(), "{bad}: {}", text(&o));
        assert!(text(&o).contains("which is not a branch name"), "{bad}: {}", text(&o));
        assert!(text(&o).contains("nothing is pushed"), "{bad}: {}", text(&o));
        assert_eq!(w.origin_has("bump"), None, "{bad}");
    }
}

#[test]
fn a_stale_list_of_open_pull_requests_sends_nothing() {
    let w = world();
    std::fs::write(w.t.path().join("open-head"), "HTTP/2.0 200 OK\nX-Cake-Stale: 1").unwrap();
    let o = w.open_with_path("bump", &["--apply"], None);
    assert!(!o.status.success(), "{}", text(&o));
    assert!(text(&o).contains("stale answer"), "{}", text(&o));
    assert_eq!(w.origin_has("bump"), None);
    assert!(!w.posted());
}

#[test]
fn the_open_pull_request_lookup_encodes_the_owner_and_the_branch() {
    let w = world();
    git(&w.work, &["branch", "a&state=closed", "bump"]);
    let o = w.open_with_path("a&state=closed", &[], None);
    assert!(o.status.success(), "{}", text(&o));
    let calls = std::fs::read_to_string(w.t.path().join("calls.log")).unwrap_or_default();
    assert!(
        calls.contains("repos/o/r/pulls?state=open&head=o%3Aa%26state%3Dclosed "),
        "{calls}"
    );
    assert_eq!(w.origin_has("a&state=closed"), None);
    assert!(!w.posted());
}

#[test]
fn a_created_pull_request_with_another_link_is_not_said_as_opened() {
    let w = world();
    let local = git(&w.work, &["rev-parse", "bump"]);
    let mut first = true;
    for made in [
        r#"{"number":7,"html_url":"https://example.com/o/r/pull/7"}"#,
        r#"{"number":7,"html_url":"https://github.com/o/other/pull/7"}"#,
        r#"{"number":7,"html_url":"https://github.com/o/r/pull/8"}"#,
        r#"{"number":7,"html_url":"https://github.com/o/r/pull/7/files"}"#,
        r#"{"number":7,"html_url":"x"}"#,
        r#"{"number":7}"#,
    ] {
        std::fs::write(w.t.path().join("made"), made).unwrap();
        let o = w.open_with_path("bump", &["--apply"], None);
        assert!(!o.status.success(), "{made}: {}", text(&o));
        assert!(
            text(&o).contains("with a link that is not https://github.com/o/r/pull/7"),
            "{made}: {}",
            text(&o)
        );
        // the error says what the push half did: pushed the first time, already there after
        let said = if first {
            "the branch was pushed"
        } else {
            "the branch was already there and was not pushed"
        };
        assert!(text(&o).contains(said), "{made}: {}", text(&o));
        assert_eq!(w.origin_has("bump"), Some(local.clone()), "{made}");
        first = false;
    }
}
