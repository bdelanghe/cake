//! `cake issue create <owner>/<repo> --title TEXT --why TEXT [--body-file FILE] [--label NAME]
//! [--apply]`: one issue, a title and at most a body and one label, dry by default, logged.
//! Every test has a stand-in gh (`CAKE_GH`) in a temp dir. It is signed in as `me`. `me/app`
//! takes issues and holds the label `claimed`; `me/old` is archived; `me/quiet` has its issues
//! off; `me/moved` answers as `me/app2`; `me/odd` does not say whether it is archived; every
//! other repository and label is a 404. A POST's body is kept in `posted.json`, and its answer
//! is the file `answer` (status line, blank line, JSON).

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
             *'POST repos/me/app/issues '*) cat > \"$root/posted.json\"; cat \"$root/answer\" ;;\n\
             *'GET user -i'*) cat > /dev/null; printf 'HTTP/2.0 200 OK\\n\\n{{\"login\":\"me\"}}' ;;\n\
             *'GET repos/me/app/labels/claimed -i'*) cat > /dev/null; printf 'HTTP/2.0 200 OK\\n\\n{{\"name\":\"claimed\"}}' ;;\n\
             *'GET repos/me/app/labels/broken -i'*) cat > /dev/null; printf 'HTTP/2.0 500 Oops\\n\\n{{}}' ;;\n\
             *'GET repos/me/app/labels/other -i'*) cat > /dev/null; printf 'HTTP/2.0 200 OK\\n\\n{{\"name\":\"another\"}}' ;;\n\
             *'GET repos/me/app -i'*) cat > /dev/null; printf 'HTTP/2.0 200 OK\\n\\n{{\"full_name\":\"me/app\",\"archived\":false,\"has_issues\":true}}' ;;\n\
             *'GET repos/me/old -i'*) cat > /dev/null; printf 'HTTP/2.0 200 OK\\n\\n{{\"full_name\":\"me/old\",\"archived\":true,\"has_issues\":true}}' ;;\n\
             *'GET repos/me/quiet -i'*) cat > /dev/null; printf 'HTTP/2.0 200 OK\\n\\n{{\"full_name\":\"me/quiet\",\"archived\":false,\"has_issues\":false}}' ;;\n\
             *'GET repos/me/moved -i'*) cat > /dev/null; printf 'HTTP/2.0 200 OK\\n\\n{{\"full_name\":\"me/app2\",\"archived\":false,\"has_issues\":true}}' ;;\n\
             *'GET repos/me/odd -i'*) cat > /dev/null; printf 'HTTP/2.0 200 OK\\n\\n{{\"full_name\":\"me/odd\",\"has_issues\":true}}' ;;\n\
             *'GET repos/me/broken -i'*) cat > /dev/null; printf 'HTTP/2.0 500 Oops\\n\\n{{}}' ;;\n\
             *) cat > /dev/null; printf 'HTTP/2.0 404 Not Found\\n\\n{{}}' ;;\n\
             esac\n",
            root = t.path().display()
        ),
    );
    // the run `script` makes to wait out ETXTBSY logs a call: start the log empty
    let _ = std::fs::remove_file(t.path().join("calls.log"));
    let log = t.path().join("state/issue-create.jsonl");
    W { t, gh, log }
}

/// The answer GitHub gives for an issue opened as asked.
const MADE: &str = r#"{"number":7,"html_url":"https://github.com/me/app/issues/7","title":"a claim","state":"open","labels":[{"name":"claimed"}]}"#;

impl W {
    /// What the stand-in answers a POST with.
    fn answer(&self, status: &str, json: &str) {
        std::fs::write(self.t.path().join("answer"), format!("HTTP/2.0 {status}\n\n{json}")).unwrap();
    }

    /// A body file in the temp dir, and its path.
    fn body(&self, text: &str) -> String {
        let p = self.t.path().join("body.md");
        std::fs::write(&p, text).unwrap();
        p.to_str().unwrap().to_string()
    }

    /// `cake issue create <words>`, with the log in the temp dir.
    fn cake(&self, words: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_cake"))
            .current_dir(self.t.path())
            .args(["issue", "create"])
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
    let o = w.cake(&["me/app", "--title", "a claim", "--why", "a trial", "--label", "claimed"]);
    assert!(o.status.success(), "{}", text(&o));
    let out = text(&o);
    assert!(out.contains("would open an issue in me/app, as me: POST /repos/me/app/issues"), "{out}");
    assert!(out.contains("no body, label `claimed`"), "{out}");
    assert!(out.contains("dry run. To act: add --apply"), "{out}");
    assert!(!w.calls().contains("POST"), "{}", w.calls());
    assert!(w.posted().is_none());
    assert!(!w.log.exists());
}

#[test]
fn apply_opens_the_issue_with_the_title_the_body_and_the_label_alone() {
    let w = world();
    w.answer("201 Created", MADE);
    let body = w.body("held by the lane\n");
    let o = w.cake(&[
        "me/app", "--title", "a claim", "--why", "a trial", "--label", "claimed", "--body-file", body.as_str(), "--apply",
    ]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(text(&o).contains("opened me/app#7: https://github.com/me/app/issues/7"), "{}", text(&o));
    assert_eq!(
        w.posted().unwrap(),
        serde_json::json!({ "title": "a claim", "body": "held by the lane\n", "labels": ["claimed"] })
    );
    assert_eq!(w.calls().matches("POST").count(), 1, "{}", w.calls());
    assert_eq!(w.steps(), ["asking", "created"]);
    let log = std::fs::read_to_string(&w.log).unwrap();
    let first: serde_json::Value = serde_json::from_str(log.lines().next().unwrap()).unwrap();
    assert_eq!(first["repo"], "me/app");
    assert_eq!(first["title"], "a claim");
    assert_eq!(first["label"], "claimed");
    assert_eq!(first["by"], "me");
    assert_eq!(first["why"], "a trial");
    let last: serde_json::Value = serde_json::from_str(log.lines().last().unwrap()).unwrap();
    assert_eq!(last["more"]["number"], 7);
}

#[test]
fn apply_with_a_title_alone_sends_the_title_alone() {
    let w = world();
    w.answer(
        "201 Created",
        r#"{"number":8,"html_url":"https://github.com/me/app/issues/8","title":"bare","state":"open","labels":[]}"#,
    );
    let o = w.cake(&["me/app", "--title", "bare", "--why", "x", "--apply"]);
    assert!(o.status.success(), "{}", text(&o));
    assert_eq!(w.posted().unwrap(), serde_json::json!({ "title": "bare" }));
    assert_eq!(w.steps(), ["asking", "created"]);
}

#[test]
fn refusals_send_nothing_and_log_nothing() {
    let w = world();
    w.answer("201 Created", MADE);
    let empty = w.t.path().join("empty.md");
    std::fs::write(&empty, " \n").unwrap();
    let empty = empty.to_str().unwrap().to_string();
    let leak = w.t.path().join("leak.md");
    std::fs::write(&leak, "see https://someone:hunter2@example.com/x\n").unwrap();
    let leak = leak.to_str().unwrap().to_string();
    let cases: Vec<(Vec<&str>, &str)> = vec![
        (vec!["me/old", "--title", "t", "--why", "x", "--apply"], "is archived"),
        (vec!["me/quiet", "--title", "t", "--why", "x", "--apply"], "issues turned off"),
        (vec!["me/moved", "--title", "t", "--why", "x", "--apply"], "renamed or moved"),
        (vec!["me/odd", "--title", "t", "--why", "x", "--apply"], "did not say `archived`"),
        (vec!["me/broken", "--title", "t", "--why", "x", "--apply"], "the repository could not be read"),
        (vec!["me/none", "--title", "t", "--why", "x", "--apply"], "the repository could not be read"),
        // a label is never made on the way
        (vec!["me/app", "--title", "t", "--why", "x", "--label", "new", "--apply"], "has no label `new`"),
        (vec!["me/app", "--title", "t", "--why", "x", "--label", "broken", "--apply"], "the label could not be read"),
        (vec!["me/app", "--title", "t", "--why", "x", "--label", "other", "--apply"], "answered for the label `another`"),
        (vec!["me/app", "--title", "t", "--why", "x", "--label", "a/b", "--apply"], "is not a label this verb names"),
        (vec!["me/app", "--title", "t", "--why", "x", "--label", "..", "--apply"], "is not a label this verb names"),
        (vec!["me/app", "--why", "x", "--apply"], "--title is needed"),
        (vec!["me/app", "--title", "t", "--apply"], "--why is needed"),
        // a flag's value is never read as --apply, and a flag is never read as a value
        (vec!["me/app", "--title", "t", "--why", "--apply"], "--why is given without a value"),
        (vec!["me/app", "--title", "--apply", "--why", "x"], "--title is given without a value"),
        (vec!["me/app", "--title", "t", "--why", "x", "--apply", "--apply"], "is given twice"),
        (vec!["me/app", "--title", "t", "--why", "x", "--apply", "--assignee", "me"], "is not a flag of this verb"),
        (vec!["me/app", "--title", "t", "--why", "x", "--body-file", "no-such-file", "--apply"], "could not be read"),
        (vec!["me/app", "--title", "t", "--why", "x", "--body-file", empty.as_str(), "--apply"], "is empty"),
        (vec!["me/app", "--title", "t", "--why", "x", "--body-file", leak.as_str(), "--apply"], "a URL with a credential"),
        (vec!["me/app?x", "--title", "t", "--why", "x", "--apply"], "GitHub would hold"),
    ];
    for (words, why) in cases {
        let o = w.cake(&words);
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
        ("422 Unprocessable Entity", r#"{"message":"Validation Failed"}"#, "may or may not be open"),
        ("200 OK", MADE, "may or may not be open"),
        ("201 Created", r#"{"html_url":"https://github.com/me/app/issues/7","title":"a claim","state":"open","labels":[{"name":"claimed"}]}"#, "named no number"),
        ("201 Created", r#"{"number":0,"html_url":"https://github.com/me/app/issues/7","title":"a claim","state":"open","labels":[{"name":"claimed"}]}"#, "named no number"),
        ("201 Created", r#"{"number":7,"title":"a claim","state":"open","labels":[{"name":"claimed"}]}"#, "named no html_url"),
        ("201 Created", r#"{"number":7,"html_url":"https://github.com/me/app/issues/7","title":"another","state":"open","labels":[{"name":"claimed"}]}"#, "but its title is"),
        ("201 Created", r#"{"number":7,"html_url":"https://github.com/me/app/issues/7","title":"a claim","state":"closed","labels":[{"name":"claimed"}]}"#, "not open"),
        ("201 Created", r#"{"number":7,"html_url":"https://github.com/me/app/issues/7","title":"a claim","state":"open","labels":[]}"#, "does not carry the label `claimed`"),
        ("201 Created", r#"{"number":7,"html_url":"https://github.com/me/app/issues/7","title":"a claim","state":"open"}"#, "does not carry the label `claimed`"),
        ("201 Created", r#"{"number":7,"html_url":"https://example.com/me/app/issues/7","title":"a claim","state":"open","labels":[{"name":"claimed"}]}"#, "the answer's link is not https://github.com/me/app/issues/7"),
        ("201 Created", r#"{"number":7,"html_url":"https://github.com/me/app/issues/8","title":"a claim","state":"open","labels":[{"name":"claimed"}]}"#, "the answer's link is not https://github.com/me/app/issues/7"),
        ("201 Created", r#"{"number":7,"html_url":"https://github.com/me/other/issues/7","title":"a claim","state":"open","labels":[{"name":"claimed"}]}"#, "the answer's link is not https://github.com/me/app/issues/7"),
    ] {
        let w = world();
        w.answer(status, json);
        let o = w.cake(&["me/app", "--title", "a claim", "--why", "x", "--label", "claimed", "--apply"]);
        assert!(!o.status.success(), "{status} {json}: {}", text(&o));
        assert!(text(&o).contains(why), "{status} {json}: {}", text(&o));
        assert!(!text(&o).contains("opened me/app#"), "{}", text(&o));
        // An answer not held to what was asked never says the issue is open: every such error
        // says it may be, and to read the issues before asking again.
        assert!(text(&o).contains("may or may not be open"), "{status} {json}: {}", text(&o));
        assert!(!text(&o).contains(" is open"), "{status} {json}: {}", text(&o));
        assert_eq!(w.steps(), ["asking", "failed"], "{status} {json}");
    }
}

#[test]
fn a_log_that_cannot_be_written_means_nothing_is_sent() {
    let w = world();
    w.answer("201 Created", MADE);
    // the log's folder is a file: it cannot be made
    std::fs::write(w.t.path().join("state"), "a file").unwrap();
    let o = w.cake(&["me/app", "--title", "a claim", "--why", "x", "--apply"]);
    assert!(!o.status.success(), "{}", text(&o));
    assert!(text(&o).contains("nothing was sent"), "{}", text(&o));
    assert!(!w.calls().contains("POST"), "{}", w.calls());
}

#[test]
fn a_stale_answer_is_never_said_as_an_opened_issue() {
    let w = world();
    std::fs::write(
        w.t.path().join("answer"),
        format!("HTTP/2.0 201 Created\nX-Cake-Stale: 1\n\n{MADE}"),
    )
    .unwrap();
    let o = w.cake(&["me/app", "--title", "a claim", "--why", "x", "--label", "claimed", "--apply"]);
    assert!(!o.status.success(), "{}", text(&o));
    assert!(text(&o).contains("may or may not be open"), "{}", text(&o));
    assert!(!text(&o).contains("opened me/app#"), "{}", text(&o));
    assert_eq!(w.steps(), ["asking", "failed"]);
}
