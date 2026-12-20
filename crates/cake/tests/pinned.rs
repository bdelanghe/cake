//! `cake pinned <head>`, offline: intents and Codex verdict files written by the test under a
//! state directory of its own.

use std::path::Path;
use std::process::{Command, Output};

const HEAD: &str = "7f2ae780c0ffee00112233445566778899aabbcc";

fn state() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    for sub in [
        "chitin/pending",
        "chitin/approved",
        "runs/logs/codex",
        "land-queue/verdicts",
    ] {
        std::fs::create_dir_all(d.path().join(sub)).unwrap();
    }
    d
}

fn cake_pinned(state: &Path, extra: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_cake"))
        .current_dir(state)
        .env("HOME", state.join("home"))
        .env("XDG_STATE_HOME", state)
        .arg("pinned")
        .args(extra)
        .output()
        .unwrap()
}

fn out(o: &Output) -> String {
    assert!(
        o.status.success(),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).into_owned()
}

#[test]
fn a_head_no_record_names_is_not_pinned() {
    let d = state();
    std::fs::write(
        d.path().join("chitin/approved/a.json"),
        r#"{"frame":{"text":"land --prs 3@1111111111111111111111111111111111111111"}}"#,
    )
    .unwrap();
    assert!(out(&cake_pinned(d.path(), &[HEAD])).starts_with("not pinned:"));
    let v: serde_json::Value =
        serde_json::from_str(&out(&cake_pinned(d.path(), &[HEAD, "--json"]))).unwrap();
    assert_eq!(v["pinned"], false);
    assert_eq!(v["pins"].as_array().unwrap().len(), 0);
}

#[test]
fn an_approved_intent_and_a_codex_refusal_each_pin_the_head() {
    let d = state();
    std::fs::write(
        d.path().join("chitin/approved/a.json"),
        format!(r#"{{"frame":{{"text":"land --prs 9@{HEAD}"}}}}"#),
    )
    .unwrap();
    std::fs::write(
        d.path().join("runs/logs/codex/run-home-9-7f2ae780.out.last"),
        "one finding\nVERDICT: REFUSE\n",
    )
    .unwrap();
    let text = out(&cake_pinned(d.path(), &[HEAD]));
    assert!(text.contains("pinned: an approved intent names"), "{text}");
    assert!(text.contains("pinned: a Codex REFUSED names"), "{text}");
    let v: serde_json::Value =
        serde_json::from_str(&out(&cake_pinned(d.path(), &[HEAD, "--json"]))).unwrap();
    assert_eq!(v["pinned"], true);
    assert_eq!(v["pins"][0]["kind"], "approved-intent");
    assert_eq!(v["pins"][1]["kind"], "codex-refused");
}

#[test]
fn a_short_id_or_a_missing_directory_fails_and_does_not_answer() {
    let d = state();
    let short = cake_pinned(d.path(), &[&HEAD[..12]]);
    assert!(!short.status.success());
    assert!(short.stdout.is_empty());
    let gone = d.path().join("nowhere");
    let missing = cake_pinned(d.path(), &[HEAD, "--verdicts", gone.to_str().unwrap()]);
    assert!(!missing.status.success());
    assert!(missing.stdout.is_empty());
}
