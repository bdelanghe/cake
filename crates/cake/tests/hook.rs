//! `cake hook pre-tool-use` as the plugin runs it: an event on stdin, lines in the log, silence, exit 0.

use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Output, Stdio};

fn hook(dir: &Path, stdin: &str, extra: &[&str]) -> Output {
    let mut c = Command::new(env!("CARGO_BIN_EXE_cake"))
        .current_dir(dir)
        .env("HOME", dir.join("home"))
        .env("XDG_STATE_HOME", dir.join("state"))
        .args(["hook", "pre-tool-use", "--now", "7"])
        .args(extra)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    c.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
    c.wait_with_output().unwrap()
}

fn event(command: &str) -> String {
    serde_json::json!({
        "session_id": "s1",
        "cwd": "/w",
        "hook_event_name": "PreToolUse",
        "tool_name": "Bash",
        "tool_input": { "command": command },
    })
    .to_string()
}

#[test]
fn a_write_verb_is_appended_to_the_default_log_and_nothing_is_printed() {
    let d = tempfile::tempdir().unwrap();
    let log = d.path().join("state/cake/vcs-writes.jsonl");
    for c in ["git status", "git commit -m x && git push", "gh pr merge 3"] {
        let o = hook(d.path(), &event(c), &[]);
        assert!(o.status.success());
        assert!(o.stdout.is_empty(), "{}", String::from_utf8_lossy(&o.stdout));
        assert!(o.stderr.is_empty(), "{}", String::from_utf8_lossy(&o.stderr));
    }
    assert_eq!(
        std::fs::read_to_string(&log).unwrap(),
        "{\"cwd\":\"/w\",\"session\":\"s1\",\"tool\":\"git\",\"ts\":7,\"verb\":\"commit\"}\n\
         {\"cwd\":\"/w\",\"session\":\"s1\",\"tool\":\"git\",\"ts\":7,\"verb\":\"push\"}\n\
         {\"cwd\":\"/w\",\"session\":\"s1\",\"tool\":\"gh\",\"ts\":7,\"verb\":\"pr merge\"}\n"
    );
}

#[test]
fn a_read_or_another_tool_writes_no_log_at_all() {
    let d = tempfile::tempdir().unwrap();
    let other = serde_json::json!({"tool_name": "Read", "tool_input": {"file_path": "git push"}});
    for e in [event("git log && gh auth status && jj st"), other.to_string()] {
        assert!(hook(d.path(), &e, &[]).status.success());
    }
    assert!(!d.path().join("state").exists());
}

#[test]
fn it_exits_zero_and_silent_on_anything() {
    let d = tempfile::tempdir().unwrap();
    // a log that cannot be written: its parent is a file
    std::fs::write(d.path().join("file"), "").unwrap();
    let blocked = d.path().join("file/log.jsonl");
    for (stdin, extra) in [
        ("", vec![]),
        ("not json", vec![]),
        ("{\"tool_name\":\"Bash\"}", vec![]),
        (
            event("git push").as_str(),
            vec!["--log", blocked.to_str().unwrap()],
        ),
    ] {
        let o = hook(d.path(), stdin, &extra);
        assert!(o.status.success(), "{stdin}");
        assert!(o.stdout.is_empty() && o.stderr.is_empty(), "{stdin}");
    }
    assert!(!d.path().join("state").exists());
}

#[test]
fn the_log_flag_names_the_file() {
    let d = tempfile::tempdir().unwrap();
    let log = d.path().join("elsewhere/w.jsonl");
    let o = hook(d.path(), &event("jj git push"), &["--log", log.to_str().unwrap()]);
    assert!(o.status.success());
    assert_eq!(
        std::fs::read_to_string(&log).unwrap(),
        "{\"cwd\":\"/w\",\"session\":\"s1\",\"tool\":\"jj\",\"ts\":7,\"verb\":\"git push\"}\n"
    );
    assert!(!d.path().join("state").exists());
}

/// A gh call that reads GitHub is appended to its own log, beside the write log, and nothing is
/// printed: this is how the sessions still reading GitHub by hand are counted.
#[test]
fn a_gh_read_goes_to_its_own_log_and_the_write_log_stays_for_writes() {
    let d = tempfile::tempdir().unwrap();
    for c in ["gh pr view 3", "gh pr checks 3 --watch", "gh pr merge 3"] {
        let o = hook(d.path(), &event(c), &[]);
        assert!(o.status.success());
        assert!(o.stdout.is_empty() && o.stderr.is_empty());
    }
    assert_eq!(
        std::fs::read_to_string(d.path().join("state/cake/gh-reads.jsonl")).unwrap(),
        "{\"cwd\":\"/w\",\"session\":\"s1\",\"tool\":\"gh\",\"ts\":7,\"verb\":\"pr view\"}\n\
         {\"cwd\":\"/w\",\"session\":\"s1\",\"tool\":\"gh\",\"ts\":7,\"verb\":\"pr checks watch\"}\n"
    );
    assert_eq!(
        std::fs::read_to_string(d.path().join("state/cake/vcs-writes.jsonl")).unwrap(),
        "{\"cwd\":\"/w\",\"session\":\"s1\",\"tool\":\"gh\",\"ts\":7,\"verb\":\"pr merge\"}\n"
    );
    // --reads-log names the file
    let named = d.path().join("elsewhere/r.jsonl");
    hook(d.path(), &event("gh run list"), &["--reads-log", named.to_str().unwrap()]);
    assert!(std::fs::read_to_string(&named).unwrap().contains("\"verb\":\"run list\""));
    // with --log alone, the reads go beside that file
    let w = d.path().join("other/w.jsonl");
    hook(d.path(), &event("gh run view 9"), &["--log", w.to_str().unwrap()]);
    assert!(
        std::fs::read_to_string(d.path().join("other/gh-reads.jsonl"))
            .unwrap()
            .contains("\"verb\":\"run view\"")
    );
}
