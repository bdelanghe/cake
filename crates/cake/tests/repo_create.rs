//! `cake repo create <owner>/<name> --private|--public --why TEXT [--apply]`: one empty
//! repository, nothing else set, dry by default, logged. Every test has a stand-in gh
//! (`CAKE_GH`) in a temp dir. It is signed in as `me`; `me` and `other` are users and `org` is
//! an organization; `me/taken` exists; every other repository is a 404. A POST's body is kept
//! in `posted.json`, and its answer is the file `answer` (status line, blank line, JSON).

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// Write an executable script, then run it once until it is no longer busy being written
/// (ETXTBSY), as tests/pr_open.rs does.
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
    gh: PathBuf,
    log: PathBuf,
}

fn world() -> W {
    let t = tempfile::tempdir().unwrap();
    let gh = t.path().join("gh");
    script(
        &gh,
        &format!(
            "#!/bin/sh\nroot='{root}'\necho \"gh $*\" >> \"$root/calls.log\"\ncase \"$*\" in\n\
             *'POST user/repos '*|*'POST orgs/org/repos '*) cat > \"$root/posted.json\"; cat \"$root/answer\" ;;\n\
             *'GET user -i'*) cat > /dev/null; printf 'HTTP/2.0 200 OK\\n\\n{{\"login\":\"me\"}}' ;;\n\
             *'GET users/me -i'*) cat > /dev/null; printf 'HTTP/2.0 200 OK\\n\\n{{\"login\":\"me\",\"type\":\"User\"}}' ;;\n\
             *'GET users/other -i'*) cat > /dev/null; printf 'HTTP/2.0 200 OK\\n\\n{{\"login\":\"other\",\"type\":\"User\"}}' ;;\n\
             *'GET users/org -i'*) cat > /dev/null; printf 'HTTP/2.0 200 OK\\n\\n{{\"login\":\"org\",\"type\":\"Organization\"}}' ;;\n\
             *'GET users/odd -i'*) cat > /dev/null; printf 'HTTP/2.0 200 OK\\n\\n{{\"login\":\"odd\"}}' ;;\n\
             *'GET repos/me/taken -i'*) cat > /dev/null; printf 'HTTP/2.0 200 OK\\n\\n{{\"full_name\":\"me/taken\"}}' ;;\n\
             *'GET repos/me/broken -i'*) cat > /dev/null; printf 'HTTP/2.0 500 Oops\\n\\n{{}}' ;;\n\
             *) cat > /dev/null; printf 'HTTP/2.0 404 Not Found\\n\\n{{}}' ;;\n\
             esac\n",
            root = t.path().display()
        ),
    );
    // the run `script` makes to wait out ETXTBSY logs a call: start the log empty
    let _ = std::fs::remove_file(t.path().join("calls.log"));
    let log = t.path().join("state/repo-create.jsonl");
    W { t, gh, log }
}

impl W {
    /// What the stand-in answers a POST with.
    fn answer(&self, status: &str, json: &str) {
        std::fs::write(self.t.path().join("answer"), format!("HTTP/2.0 {status}\n\n{json}")).unwrap();
    }

    /// `cake repo create <words>`, with the log in the temp dir.
    fn cake(&self, words: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_cake"))
            .current_dir(self.t.path())
            .args(["repo", "create"])
            .args(words)
            .args(["--log", self.log.to_str().unwrap()])
            .env("CAKE_GH", &self.gh)
            .env_remove("CAKE_GITHUB")
            .output()
            .unwrap()
    }

    fn calls(&self) -> String {
        std::fs::read_to_string(self.t.path().join("calls.log")).unwrap_or_default()
    }

    fn posted(&self) -> Option<serde_json::Value> {
        let s = std::fs::read_to_string(self.t.path().join("posted.json")).ok()?;
        Some(serde_json::from_str(&s).unwrap())
    }

    /// The log's `step` of each line, in order.
    fn steps(&self) -> Vec<String> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap()["step"].as_str().unwrap().to_string())
            .collect()
    }
}

fn text(o: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))
}

#[test]
fn a_dry_run_reads_and_sends_nothing() {
    let w = world();
    let o = w.cake(&["me/new", "--private", "--why", "a trial"]);
    assert!(o.status.success(), "{}", text(&o));
    let out = text(&o);
    assert!(out.contains("would create me/new (private), as me: POST /user/repos"), "{out}");
    assert!(out.contains("dry run. To act: add --apply"), "{out}");
    assert!(!w.calls().contains("POST"), "{}", w.calls());
    assert!(w.posted().is_none());
    assert!(!w.log.exists());
}

#[test]
fn apply_creates_a_users_private_repository_with_the_name_and_visibility_alone() {
    let w = world();
    w.answer("201 Created", r#"{"full_name":"me/new","private":true,"html_url":"https://github.com/me/new"}"#);
    let o = w.cake(&["me/new", "--private", "--why", "a trial", "--apply"]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(text(&o).contains("created me/new (private): https://github.com/me/new"), "{}", text(&o));
    assert_eq!(w.posted().unwrap(), serde_json::json!({ "name": "new", "private": true }));
    assert_eq!(w.calls().matches("POST").count(), 1, "{}", w.calls());
    assert!(w.calls().contains("POST user/repos "), "{}", w.calls());
    assert_eq!(w.steps(), ["asking", "created"]);
    let log = std::fs::read_to_string(&w.log).unwrap();
    let first: serde_json::Value = serde_json::from_str(log.lines().next().unwrap()).unwrap();
    assert_eq!(first["repo"], "me/new");
    assert_eq!(first["visibility"], "private");
    assert_eq!(first["by"], "me");
    assert_eq!(first["why"], "a trial");
}

#[test]
fn apply_creates_an_organizations_public_repository_only_when_public_is_said() {
    let w = world();
    w.answer("201 Created", r#"{"full_name":"org/tool","private":false,"html_url":"https://github.com/org/tool"}"#);
    let o = w.cake(&["org/tool", "--public", "--why", "its check is clean", "--apply"]);
    assert!(o.status.success(), "{}", text(&o));
    assert_eq!(w.posted().unwrap(), serde_json::json!({ "name": "tool", "private": false }));
    assert!(w.calls().contains("POST orgs/org/repos "), "{}", w.calls());
    assert_eq!(w.steps(), ["asking", "created"]);
}

#[test]
fn refusals_send_nothing_and_log_nothing() {
    let w = world();
    w.answer("201 Created", r#"{"full_name":"me/new","private":true,"html_url":"https://github.com/me/new"}"#);
    let cases: [(&[&str], &str); 11] = [
        (&["me/taken", "--private", "--why", "x", "--apply"], "already exists"),
        (&["me/broken", "--private", "--why", "x", "--apply"], "could not be read"),
        (&["other/new", "--private", "--why", "x", "--apply"], "by that user alone"),
        (&["odd/new", "--private", "--why", "x", "--apply"], "named no type"),
        (&["nobody/new", "--private", "--why", "x", "--apply"], "the owner could not be read"),
        (&["me/new", "--why", "x", "--apply"], "exactly one of --private and --public"),
        (&["me/new", "--private", "--public", "--why", "x", "--apply"], "exactly one of --private and --public"),
        (&["me/new", "--private", "--apply"], "--why is needed"),
        // a flag's value is never read as --apply, and a flag is never read as a value
        (&["me/new", "--private", "--why", "--apply"], "--why is given without a value"),
        (&["me/new.git", "--private", "--why", "x", "--apply"], "GitHub keeps as written"),
        (&["me/new", "--private", "--why", "x", "--apply", "--description", "d"], "is not a flag of this verb"),
    ];
    for (words, why) in cases {
        let o = w.cake(words);
        assert!(!o.status.success(), "{words:?}: {}", text(&o));
        assert!(text(&o).contains(why), "{words:?}: {}", text(&o));
    }
    assert!(!w.calls().contains("POST"), "{}", w.calls());
    assert!(w.posted().is_none());
    assert!(!w.log.exists());
}

#[test]
fn an_answer_that_is_not_what_was_asked_is_an_error_and_is_logged_as_failed() {
    for (status, json, why) in [
        ("422 Unprocessable Entity", r#"{"message":"name already exists on this account"}"#, "may or may not exist"),
        ("201 Created", r#"{"full_name":"me/new","private":false,"html_url":"https://github.com/me/new"}"#, "its `private` is false, not true"),
        ("201 Created", r#"{"full_name":"me/new","html_url":"https://github.com/me/new"}"#, "its `private` is null, not true"),
        ("201 Created", r#"{"full_name":"me/other","private":true,"html_url":"https://github.com/me/other"}"#, "under another name"),
        ("201 Created", r#"{"full_name":"me/new","private":true}"#, "named no html_url"),
        ("200 OK", r#"{"full_name":"me/new","private":true,"html_url":"https://github.com/me/new"}"#, "may or may not exist"),
    ] {
        let w = world();
        w.answer(status, json);
        let o = w.cake(&["me/new", "--private", "--why", "x", "--apply"]);
        assert!(!o.status.success(), "{status} {json}: {}", text(&o));
        assert!(text(&o).contains(why), "{status} {json}: {}", text(&o));
        assert!(!text(&o).contains("created me/new"), "{}", text(&o));
        assert_eq!(w.steps(), ["asking", "failed"], "{status} {json}");
    }
}

#[test]
fn a_log_that_cannot_be_written_means_nothing_is_sent() {
    let w = world();
    w.answer("201 Created", r#"{"full_name":"me/new","private":true,"html_url":"https://github.com/me/new"}"#);
    // the log's folder is a file: it cannot be made
    std::fs::write(w.t.path().join("state"), "a file").unwrap();
    let o = w.cake(&["me/new", "--private", "--why", "x", "--apply"]);
    assert!(!o.status.success(), "{}", text(&o));
    assert!(text(&o).contains("nothing was sent"), "{}", text(&o));
    assert!(!w.calls().contains("POST"), "{}", w.calls());
}
