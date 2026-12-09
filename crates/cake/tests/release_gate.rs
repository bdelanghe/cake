//! `cake release-gate`: a commit that is not proven is refused. Offline: a stand-in gh.

use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};

use serde_json::{Value, json};

const SHA: &str = "1111111111111111111111111111111111111111";

fn run(id: u64, name: &str, status: &str, conclusion: Value) -> Value {
    json!({"id": id, "name": name, "status": status, "conclusion": conclusion, "head_sha": SHA, "app": {"slug": "github-actions"}})
}

fn green(id: u64, name: &str) -> Value {
    run(id, name, "completed", json!("success"))
}

/// Run the gate over `runs`, with `compare` the commit's place against main.
fn gate(compare: &str, runs: &[Value], args: &[&str]) -> (bool, String) {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    let page = json!({"total_count": runs.len(), "check_runs": runs}).to_string();
    std::fs::write(p.join("runs.json"), page).unwrap();
    std::fs::write(p.join("compare.json"), json!({"status": compare}).to_string()).unwrap();
    let gh = p.join("gh");
    std::fs::write(
        &gh,
        format!(
            "#!/bin/sh\ncat > /dev/null\nok() {{ printf 'HTTP/2.0 200 OK\\n\\n'; }}\ncase \"$*\" in\n\
             *check-runs*) ok; cat '{d}/runs.json' ;;\n\
             *compare/main...{SHA}*) ok; cat '{d}/compare.json' ;;\n\
             *) printf 'HTTP/2.0 404 Not Found\\n\\n{{\"message\":\"Not Found\"}}'; exit 1 ;;\nesac\n",
            d = p.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    // running a script just written can be ETXTBSY while another test's fork holds it (land_void.rs)
    for _ in 0..200 {
        match Command::new(&gh).stdin(Stdio::null()).output() {
            Err(e) if e.raw_os_error() == Some(26) => {
                std::thread::sleep(std::time::Duration::from_millis(10))
            }
            _ => break,
        }
    }
    let o = Command::new(env!("CARGO_BIN_EXE_cake"))
        .current_dir(p)
        .env("CAKE_GH", &gh)
        .args(["release-gate", "--github", "gh", "--github-repo", "o/r"])
        .args(args)
        .output()
        .unwrap();
    let out = [o.stdout, o.stderr].map(|b| String::from_utf8(b).unwrap()).join("");
    (o.status.success(), out)
}

const NEED: &[&str] = &["--sha", SHA, "--check", "test", "--check", "unit", "--check", "nix"];

fn refused(compare: &str, runs: &[Value], args: &[&str], why: &str) {
    let (ok, out) = gate(compare, runs, args);
    assert!(!ok && out.contains(why), "{why}: {out}");
}

#[test]
fn a_commit_on_main_with_every_named_check_green_is_proven() {
    for place in ["identical", "behind"] {
        let (ok, out) = gate(place, &[green(1, "test"), green(2, "unit"), green(3, "nix")], NEED);
        assert!(ok && out.contains("proven"), "{out}");
    }
}

#[test]
fn a_check_that_did_not_run_or_did_not_succeed_is_refused() {
    let with = |r: Value| vec![green(1, "test"), green(2, "unit"), r];
    refused("identical", &[green(1, "test"), green(3, "nix")], NEED, "unit: no run on this commit");
    refused("identical", &[], NEED, "test: no run on this commit");
    for s in ["queued", "in_progress", "waiting"] {
        refused("identical", &with(run(3, "nix", s, Value::Null)), NEED, &format!("nix: {s}"));
    }
    for c in ["failure", "cancelled", "skipped", "neutral", "timed_out", "action_required", "stale"] {
        refused("identical", &with(run(3, "nix", "completed", json!(c))), NEED, &format!("nix: {c}"));
    }
}

#[test]
fn the_latest_run_counts_and_only_one_of_github_actions_on_this_commit() {
    let all = [green(1, "test"), green(2, "unit"), green(3, "nix")];
    let mut again = all.to_vec();
    again.insert(0, run(9, "nix", "completed", json!("failure")));
    refused("identical", &again, NEED, "nix: failure");
    for (key, value) in [("app", json!({"slug": "someone"})), ("head_sha", json!("2".repeat(40)))] {
        let mut other = all.to_vec();
        other[2][key] = value;
        refused("identical", &other, NEED, "nix: no run on this commit");
    }
}

#[test]
fn a_commit_that_is_not_on_main_is_refused() {
    for place in ["ahead", "diverged"] {
        refused(place, &[green(1, "test"), green(2, "unit"), green(3, "nix")], NEED, "not on main");
    }
}

#[test]
fn a_short_id_or_no_named_check_is_refused() {
    refused("identical", &[green(1, "test")], &["--sha", "1111111", "--check", "test"], "full commit id");
    refused("identical", &[green(1, "test")], &["--sha", SHA], "--check NAME");
}
