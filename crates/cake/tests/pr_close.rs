//! `cake pr close <owner>/<repo>#<number> --head SHA --why TEXT [--apply]`: one open pull
//! request closed without a merge, pinned to the head it was read at, dry by default, logged.
//! Every test has a stand-in gh (`CAKE_GH`) in a temp dir. It is signed in as `me`. In
//! `me/app`, pull request 7 is open at `HEAD`; 8 is closed; 9 is merged; 10 answers as number
//! 11; 12 answers from `me/other`; 13 names no head; every other one is a 404. A PATCH's body
//! is kept in `patched.json`, and its answer is the file `answer` (status line, blank line,
//! JSON).

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
const MOVED: &str = "fedcba9876543210fedcba9876543210fedcba98";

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

/// A pull request as GitHub answers a read of one.
fn pull(number: u64, state: &str, merged: bool, repo: &str, head: &str) -> String {
    format!(
        r#"{{"number":{number},"state":"{state}","merged":{merged},"title":"a change","head":{{"sha":"{head}"}},"base":{{"repo":{{"full_name":"{repo}"}}}}}}"#
    )
}

fn world() -> W {
    let t = tempfile::tempdir().unwrap();
    let gh = t.path().join("gh");
    let read = |n: u64, json: &str| {
        format!("*'GET repos/me/app/pulls/{n} -i'*) cat > /dev/null; printf '%s' 'HTTP/2.0 200 OK\n\n{json}' ;;\n")
    };
    script(
        &gh,
        &format!(
            "#!/bin/sh\nroot='{root}'\necho \"gh $*\" >> \"$root/calls.log\"\ncase \"$*\" in\n\
             *'PATCH repos/me/app/pulls/7 '*) cat > \"$root/patched.json\"; cat \"$root/answer\" ;;\n\
             *'POST repos/me/app/issues/7/comments '*) cat > \"$root/commented.json\"; cat \"$root/comment_answer\" ;;\n\
             *'GET user -i'*) cat > /dev/null; printf 'HTTP/2.0 200 OK\\n\\n{{\"login\":\"me\"}}' ;;\n\
             {r7}{r8}{r9}{r10}{r12}\
             *'GET repos/me/app/pulls/13 -i'*) cat > /dev/null; printf '%s' 'HTTP/2.0 200 OK\n\n{{\"number\":13,\"state\":\"open\",\"title\":\"a change\",\"base\":{{\"repo\":{{\"full_name\":\"me/app\"}}}}}}' ;;\n\
             *'GET repos/me/app/pulls/14 -i'*) cat > /dev/null; printf 'HTTP/2.0 500 Oops\\n\\n{{}}' ;;\n\
             *) cat > /dev/null; printf 'HTTP/2.0 404 Not Found\\n\\n{{}}' ;;\n\
             esac\n",
            root = t.path().display(),
            r7 = read(7, &pull(7, "open", false, "me/app", HEAD)),
            r8 = read(8, &pull(8, "closed", false, "me/app", HEAD)),
            r9 = read(9, &pull(9, "closed", true, "me/app", HEAD)),
            r10 = read(10, &pull(11, "open", false, "me/app", HEAD)),
            r12 = read(12, &pull(12, "open", false, "me/other", HEAD)),
        ),
    );
    // the run `script` makes to wait out ETXTBSY logs a call: start the log empty
    let _ = std::fs::remove_file(t.path().join("calls.log"));
    let log = t.path().join("state/pr-close.jsonl");
    W { t, gh, log }
}

/// The answer GitHub gives for pull request 7 closed as asked.
const CLOSED: &str = r#"{"number":7,"state":"closed","merged":false,"html_url":"https://github.com/me/app/pull/7"}"#;

impl W {
    /// What the stand-in answers a PATCH with.
    fn answer(&self, status: &str, json: &str) {
        std::fs::write(self.t.path().join("answer"), format!("HTTP/2.0 {status}\n\n{json}")).unwrap();
    }

    /// `cake pr close <words>`, with the log in the temp dir.
    fn cake(&self, words: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_cake"))
            .current_dir(self.t.path())
            .args(["pr", "close"])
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

    fn patched(&self) -> Option<serde_json::Value> {
        let s = std::fs::read_to_string(self.t.path().join("patched.json")).ok()?;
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
    let o = w.cake(&["me/app#7", "--head", HEAD, "--why", "superseded"]);
    assert!(o.status.success(), "{}", text(&o));
    let out = text(&o);
    assert!(out.contains(&format!("would close me/app#7 (a change) at {HEAD}, as me: PATCH /repos/me/app/pulls/7")), "{out}");
    assert!(out.contains("dry run. To act: add --apply"), "{out}");
    assert!(!w.calls().contains("PATCH"), "{}", w.calls());
    assert!(w.patched().is_none());
    assert!(!w.log.exists());
}

#[test]
fn apply_closes_the_pull_request_with_the_state_alone() {
    let w = world();
    w.answer("200 OK", CLOSED);
    let o = w.cake(&["me/app#7", "--head", HEAD, "--why", "superseded", "--apply"]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(text(&o).contains("closed me/app#7, not merged: https://github.com/me/app/pull/7"), "{}", text(&o));
    assert_eq!(w.patched().unwrap(), serde_json::json!({ "state": "closed" }));
    assert_eq!(w.calls().matches("PATCH").count(), 1, "{}", w.calls());
    assert!(!w.calls().contains("DELETE"), "{}", w.calls());
    assert_eq!(w.steps(), ["asking", "closed"]);
    let log = std::fs::read_to_string(&w.log).unwrap();
    let first: serde_json::Value = serde_json::from_str(log.lines().next().unwrap()).unwrap();
    assert_eq!(first["repo"], "me/app");
    assert_eq!(first["number"], 7);
    assert_eq!(first["head"], HEAD);
    assert_eq!(first["by"], "me");
    assert_eq!(first["why"], "superseded");
}

#[test]
fn refusals_send_nothing_and_log_nothing() {
    let w = world();
    w.answer("200 OK", CLOSED);
    let cases: Vec<(Vec<&str>, &str)> = vec![
        // the head moved since it was read
        (vec!["me/app#7", "--head", MOVED, "--why", "x", "--apply"], "it moved since it was read"),
        (vec!["me/app#8", "--head", HEAD, "--why", "x", "--apply"], "is closed already"),
        (vec!["me/app#9", "--head", HEAD, "--why", "x", "--apply"], "is merged already"),
        (vec!["me/app#10", "--head", HEAD, "--why", "x", "--apply"], "answered for number 11, not 10"),
        (vec!["me/app#12", "--head", HEAD, "--why", "x", "--apply"], "renamed or moved"),
        (vec!["me/app#13", "--head", HEAD, "--why", "x", "--apply"], "named no sha"),
        (vec!["me/app#14", "--head", HEAD, "--why", "x", "--apply"], "the pull request could not be read"),
        (vec!["me/app#99", "--head", HEAD, "--why", "x", "--apply"], "the pull request could not be read"),
        (vec!["me/app#7", "--why", "x", "--apply"], "--head is needed"),
        (vec!["me/app#7", "--head", "0123456", "--why", "x", "--apply"], "a full commit id"),
        (vec!["me/app#7", "--head", HEAD, "--apply"], "--why is needed"),
        // a flag's value is never read as --apply, and a flag is never read as a value
        (vec!["me/app#7", "--head", HEAD, "--why", "--apply"], "--why is given without a value"),
        (vec!["me/app#7", "--head", "--apply", "--why", "x"], "--head is given without a value"),
        (vec!["me/app#7", "--head", HEAD, "--why", "x", "--apply", "--apply"], "is given twice"),
        (vec!["me/app#7", "--head", HEAD, "--why", "x", "--apply", "--delete-branch"], "is not a flag of this verb"),
        (vec!["me/app", "--head", HEAD, "--why", "x", "--apply"], "is not <owner>/<repo>#<number>"),
        (vec!["me/app#07", "--head", HEAD, "--why", "x", "--apply"], "is not <owner>/<repo>#<number>"),
    ];
    for (words, why) in cases {
        let o = w.cake(&words);
        assert!(!o.status.success(), "{words:?}: {}", text(&o));
        assert!(text(&o).contains(why), "{words:?}: {}", text(&o));
    }
    assert!(!w.calls().contains("PATCH"), "{}", w.calls());
    assert!(w.patched().is_none());
    assert!(!w.log.exists());
}

#[test]
fn an_answer_that_is_not_what_was_asked_is_an_error_and_is_logged_as_failed() {
    for (status, json, why) in [
        ("422 Unprocessable Entity", r#"{"message":"Validation Failed"}"#, "may or may not be closed"),
        ("201 Created", CLOSED, "may or may not be closed"),
        ("200 OK", r#"{"number":8,"state":"closed","merged":false,"html_url":"https://github.com/me/app/pull/8"}"#, "but for number 8, not 7"),
        ("200 OK", r#"{"number":7,"state":"open","merged":false,"html_url":"https://github.com/me/app/pull/7"}"#, "not closed"),
        ("200 OK", r#"{"number":7,"state":"closed","merged":true,"html_url":"https://github.com/me/app/pull/7"}"#, "its `merged` is true, not false"),
        ("200 OK", r#"{"number":7,"state":"closed","html_url":"https://github.com/me/app/pull/7"}"#, "its `merged` is null, not false"),
        ("200 OK", r#"{"number":7,"state":"closed","merged":false}"#, "named no html_url"),
    ] {
        let w = world();
        w.answer(status, json);
        let o = w.cake(&["me/app#7", "--head", HEAD, "--why", "x", "--apply"]);
        assert!(!o.status.success(), "{status} {json}: {}", text(&o));
        assert!(text(&o).contains(why), "{status} {json}: {}", text(&o));
        assert!(!text(&o).contains("closed me/app#7, not merged"), "{}", text(&o));
        assert_eq!(w.steps(), ["asking", "failed"], "{status} {json}");
    }
}

#[test]
fn a_log_that_cannot_be_written_means_nothing_is_sent() {
    let w = world();
    w.answer("200 OK", CLOSED);
    // the log's folder is a file: it cannot be made
    std::fs::write(w.t.path().join("state"), "a file").unwrap();
    let o = w.cake(&["me/app#7", "--head", HEAD, "--why", "x", "--apply"]);
    assert!(!o.status.success(), "{}", text(&o));
    assert!(text(&o).contains("nothing was sent"), "{}", text(&o));
    assert!(!w.calls().contains("PATCH"), "{}", w.calls());
}

/// The answer GitHub gives for the comment posted on pull request 7.
const COMMENTED: &str = r#"{"body":"closed in favour of #6","issue_url":"https://api.github.com/repos/me/app/issues/7","html_url":"https://github.com/me/app/pull/7#issuecomment-1"}"#;

impl W {
    /// What the stand-in answers the comment's POST with.
    fn comment_answer(&self, status: &str, json: &str) {
        std::fs::write(self.t.path().join("comment_answer"), format!("HTTP/2.0 {status}\n\n{json}")).unwrap();
    }

    fn commented(&self) -> Option<serde_json::Value> {
        let s = std::fs::read_to_string(self.t.path().join("commented.json")).ok()?;
        Some(serde_json::from_str(&s).unwrap())
    }
}

#[test]
fn a_dry_run_with_a_comment_posts_nothing() {
    let w = world();
    let o = w.cake(&["me/app#7", "--head", HEAD, "--why", "superseded", "--comment", "closed in favour of #6"]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(text(&o).contains("would comment first: POST /repos/me/app/issues/7/comments"), "{}", text(&o));
    assert!(!w.calls().contains("POST"), "{}", w.calls());
    assert!(!w.calls().contains("PATCH"), "{}", w.calls());
    assert!(!w.log.exists());
}

#[test]
fn apply_with_a_comment_posts_it_first_then_closes() {
    let w = world();
    w.comment_answer("201 Created", COMMENTED);
    w.answer("200 OK", CLOSED);
    let o = w.cake(&["me/app#7", "--head", HEAD, "--why", "superseded", "--comment", "closed in favour of #6", "--apply"]);
    assert!(o.status.success(), "{}", text(&o));
    assert_eq!(w.commented().unwrap(), serde_json::json!({ "body": "closed in favour of #6" }));
    assert_eq!(w.patched().unwrap(), serde_json::json!({ "state": "closed" }));
    let calls = w.calls();
    let (post, patch) = (calls.find("POST").unwrap(), calls.find("PATCH").unwrap());
    assert!(post < patch, "{calls}");
    assert_eq!(calls.matches("POST").count(), 1, "{calls}");
    assert!(!calls.contains("DELETE"), "{calls}");
    assert_eq!(w.steps(), ["asking", "commented", "closed"]);
    assert!(text(&o).contains("commented on me/app#7: https://github.com/me/app/pull/7#issuecomment-1"), "{}", text(&o));
}

#[test]
fn a_comment_that_fails_closes_nothing() {
    for (status, json, why) in [
        ("403 Forbidden", r#"{"message":"Resource not accessible"}"#, "may or may not have the comment now, and it was not closed"),
        ("200 OK", COMMENTED, "may or may not have the comment now"),
        ("201 Created", r#"{"body":"other","issue_url":"https://api.github.com/repos/me/app/issues/7","html_url":"https://github.com/me/app/pull/7#issuecomment-1"}"#, "not the one sent"),
        ("201 Created", r#"{"body":"closed in favour of #6","issue_url":"https://api.github.com/repos/me/app/issues/77","html_url":"https://github.com/me/app/pull/77#issuecomment-1"}"#, "not me/app#7"),
        ("201 Created", r#"{"body":"closed in favour of #6","issue_url":"https://evil.example/repos/me/app/issues/7","html_url":"x"}"#, "not me/app#7"),
        ("201 Created", r#"{"body":"closed in favour of #6","issue_url":"https://api.github.com/repos/me/app/issues/7"}"#, "named no html_url"),
    ] {
        let w = world();
        w.comment_answer(status, json);
        w.answer("200 OK", CLOSED);
        let o = w.cake(&["me/app#7", "--head", HEAD, "--why", "x", "--comment", "closed in favour of #6", "--apply"]);
        assert!(!o.status.success(), "{status} {json}: {}", text(&o));
        assert!(text(&o).contains(why), "{status} {json}: {}", text(&o));
        assert!(!w.calls().contains("PATCH"), "{status} {json}: {}", w.calls());
        assert_eq!(w.steps(), ["asking", "failed"], "{status} {json}");
    }
}
