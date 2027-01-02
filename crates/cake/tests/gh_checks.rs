//! `cake gh checks`: why a commit's checks failed or wait, read only under `cake budget`'s rule,
//! printing only values cake derives itself. Offline: a stand-in gh (CAKE_GH) that records each
//! call.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::{Value, json};

/// Seconds before the pools below reset.
const NOW: &str = "1797001911";
const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";

struct World {
    dir: tempfile::TempDir,
}

impl World {
    /// A stand-in gh answering, by path: `rate_limit` (the REST pool with `rest` left),
    /// `check-runs` (`runs`), `actions/jobs/<id>` (`job`) and `actions/runners` (`runners`). Every
    /// call is a line in `calls`.
    fn new(rest: u64, runs: Value, job: Value, runners: Value) -> World {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let ok = |name: &str, body: String| {
            std::fs::write(d.join(name), format!("HTTP/2.0 200 OK\n\n{body}")).unwrap();
        };
        ok(
            "rate.http",
            json!({"resources": {
                "core": {"limit": 5000, "remaining": rest, "reset": 1_797_002_411u64},
                "graphql": {"limit": 5000, "remaining": 5000, "reset": 1_797_002_448u64}}})
            .to_string(),
        );
        ok("runs.http", runs.to_string());
        ok("job.http", job.to_string());
        ok("runners.http", runners.to_string());
        let gh = d.join("gh");
        std::fs::write(
            &gh,
            format!(
                "#!/bin/sh\nd='{d}'\necho \"$*\" >> \"$d/calls\"\n\
                 case \"$*\" in\n\
                 *rate_limit*) cat \"$d/rate.http\" ;;\n\
                 *check-runs*) cat \"$d/runs.http\" ;;\n\
                 *actions/jobs/*) cat \"$d/job.http\" ;;\n\
                 *actions/runners*) cat \"$d/runners.http\" ;;\n\
                 *) echo \"gh $*\" ;;\nesac\n",
                d = d.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
        World { dir }
    }

    /// The answer at `name` (`runs.http`, `job.http`, ...) becomes a 404 with `body`.
    fn fail(&self, name: &str, body: &str) {
        std::fs::write(self.path().join(name), format!("HTTP/2.0 404 Not Found\n\n{body}")).unwrap();
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.path().join("calls")).unwrap_or_default().lines().map(String::from).collect()
    }

    /// `cake gh checks --now NOW <args>` with the stand-in gh; (status, stdout, stderr).
    fn cake(&self, args: &[&str]) -> (Option<i32>, String, String) {
        let o = Command::new(env!("CARGO_BIN_EXE_cake"))
            .current_dir(self.path())
            .env("CAKE_GH", self.path().join("gh"))
            .args(["gh", "checks", "--now", NOW])
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        (o.status.code(), String::from_utf8_lossy(&o.stdout).into(), String::from_utf8_lossy(&o.stderr).into())
    }

    /// The text and the JSON answer for the head, both expected to succeed, and the stderr of
    /// both runs.
    fn both(&self) -> (String, Value, String) {
        let (code, text, err) = self.cake(&["--github-repo", "o/r", "--head", HEAD]);
        assert_eq!(code, Some(0), "{err}");
        let (code, out, err_json) = self.cake(&["--github-repo", "o/r", "--head", HEAD, "--json"]);
        assert_eq!(code, Some(0), "{err_json}");
        (text, serde_json::from_str(&out).unwrap(), format!("{err}{err_json}"))
    }
}

fn run(id: u64, name: &str, status: &str, conclusion: Value) -> Value {
    json!({"id": id, "name": name, "status": status, "conclusion": conclusion, "app": {"slug": "github-actions"},
           "html_url": format!("https://example.invalid/runs/5/job/{id}")})
}

/// A job's JSON: its run, a URL cake must not copy, labels, a step that passed and one that failed.
fn job() -> Value {
    json!({"id": 11, "run_id": 5, "html_url": "https://example.invalid/not-copied",
           "labels": ["self-hosted", "linux"],
           "steps": [{"number": 1, "name": "Set up job", "conclusion": "success"},
                     {"number": 4, "name": "Run cargo nextest run", "conclusion": "failure"}]})
}

fn runners() -> Value {
    json!({"total_count": 3, "runners": [
        {"name": "a", "status": "online", "busy": true, "labels": [{"name": "self-hosted"}, {"name": "Linux"}]},
        {"name": "b", "status": "offline", "busy": false, "labels": [{"name": "self-hosted"}, {"name": "linux"}]},
        {"name": "c", "status": "online", "busy": false, "labels": [{"name": "self-hosted"}, {"name": "macOS"}]}]})
}

/// A world with `secret` in every name field: the failed check's name (11), the queued check's
/// name (12), a step name, a label, a runner name and a runner label, and as the status and the
/// conclusion of a third check (13).
fn tainted(secret: &str) -> World {
    let runs = json!({"total_count": 3, "check_runs": [
        run(11, &format!("unit {secret}"), "completed", json!("failure")),
        run(12, secret, "queued", Value::Null),
        run(13, secret, secret, json!(secret))]});
    let job = json!({"id": 11, "run_id": 5, "html_url": format!("https://example.invalid/{secret}"),
        "labels": ["self-hosted", secret],
        "steps": [{"number": 2, "name": secret, "conclusion": "failure"},
                  {"number": 4, "name": "Run tests", "conclusion": "failure"}]});
    let runners = json!({"total_count": 2, "runners": [
        {"name": secret, "status": "online", "busy": false, "labels": [{"name": "self-hosted"}, {"name": secret}]},
        {"name": "b", "status": "online", "busy": true, "labels": [{"name": "self-hosted"}, {"name": secret}]}]});
    World::new(4000, runs, job, runners)
}

/// Short secrets, and a token split by each of `_ - . : / ( )` and a space, built at run time.
fn secrets() -> Vec<String> {
    // a short password, a short dashed one, and one with Cyrillic lookalikes
    let mut s = vec![
        format!("{}{}", "hun", "ter2"),
        format!("pw-{}-{}", "ok", "9z8y"),
        format!("{}{}", "\u{43a}\u{43b}\u{44e}\u{447}", "x9q8"),
    ];
    for sep in ["_", "-", ".", ":", "/", "(", ")", " "] {
        s.push(["gh", "p", "qx7k", "zw9v", "Rt5m"].join(sep));
    }
    s
}

/// `secret`, and each piece of it longer than 3 characters, appear nowhere in `o`.
fn absent(secret: &str, o: &str) {
    assert!(!o.contains(secret), "{secret:?} in {o}");
    for piece in secret.split(|c: char| !c.is_ascii_alphanumeric()).filter(|p| p.len() > 3) {
        assert!(!o.contains(piece), "{piece:?} of {secret:?} in {o}");
    }
}

#[test]
fn a_failed_job_gives_its_failed_step_numbers_and_a_built_url_and_reads_no_log() {
    let runs = json!({"total_count": 2, "check_runs": [
        run(11, "unit", "completed", json!("failure")), run(12, "test", "completed", json!("success"))]});
    let w = World::new(4000, runs, job(), json!({}));
    let (text, a, _) = w.both();
    let calls = w.calls();
    assert!(calls[0].contains("rate_limit"), "the budget is read first: {calls:?}");
    assert!(calls[1].contains(&format!("repos/o/r/commits/{HEAD}/check-runs")), "{calls:?}");
    assert!(calls[2].contains("repos/o/r/actions/jobs/11 "), "the job, for its steps: {calls:?}");
    assert_eq!(calls.len() % 3, 0, "a pass reads the rate limit, the check runs and one job: {calls:?}");
    assert!(!calls.iter().any(|c| c.contains("/logs")), "{calls:?}");
    assert_eq!(
        a["checks"][0],
        json!({"id": 11, "status": "completed", "conclusion": "failure", "actions": true, "job_read": true,
               "url": "https://github.com/o/r/actions/runs/5/job/11", "failed_steps": [4]})
    );
    assert_eq!(a["checks"][1], json!({"id": 12, "status": "completed", "conclusion": "success", "actions": true}));
    assert_eq!((a["head"].clone(), a["total_count"].clone()), (json!(HEAD), json!(2)));
    assert!(text.starts_with(&format!("head {HEAD}: 2 check run(s)\n")), "{text}");
    assert!(text.contains("\ncheck 11: completed failure https://github.com/o/r/actions/runs/5/job/11\n"), "{text}");
    assert!(text.contains("\n  failed steps (numbers): 4\n"), "{text}");
    assert!(text.contains("\ncheck 12: completed success\n"), "{text}");
    assert!(text.contains("cake prints no names and reads no logs"), "{text}");
    for o in [text.as_str(), &a.to_string()] {
        assert!(!o.contains("unit") && !o.contains("example.invalid") && !o.contains("nextest"), "{o}");
    }
}

#[test]
fn a_queued_job_gives_how_many_labels_it_asks_and_runner_counts_only() {
    let runs = json!({"total_count": 1, "check_runs": [run(13, "nix", "queued", Value::Null)]});
    let w = World::new(4000, runs, job(), runners());
    let (text, a, _) = w.both();
    assert_eq!(
        a["checks"][0],
        json!({"id": 13, "status": "queued", "conclusion": null, "actions": true, "job_read": true,
               "url": "https://github.com/o/r/actions/runs/5/job/13", "labels_asked": 2, "runners_read": true,
               "runners": {"registered": 2, "online": 1, "idle": 0, "idle_runner_has_all_labels": false}})
    );
    let calls = w.calls();
    assert!(calls.iter().any(|c| c.contains("repos/o/r/actions/jobs/13 ")), "{calls:?}");
    assert_eq!(calls.iter().filter(|c| c.contains("actions/runners")).count(), 2, "once a pass: {calls:?}");
    assert!(text.contains("\ncheck 13: queued - https://github.com/o/r/actions/runs/5/job/13\n"), "{text}");
    assert!(
        text.contains("\n  asks for 2 label(s); 2 registered runner(s) carry them all, 1 online, 0 idle; an idle runner has them all: no\n"),
        "{text}"
    );
    for o in [text.as_str(), &a.to_string()] {
        assert!(!o.contains("self-hosted") && !o.contains("linux") && !o.contains("nix"), "{o}");
    }
}

#[test]
fn b1_a_secret_in_a_check_name_is_not_printed() {
    for s in secrets() {
        let (text, a, err) = tainted(&s).both();
        absent(&s, &text);
        absent(&s, &a.to_string());
        absent(&s, &err);
        assert!(a["checks"].as_array().unwrap().iter().all(|c| c.get("name").is_none()), "{a}");
    }
}

#[test]
fn b2_b3_a_status_or_conclusion_outside_githubs_list_prints_unknown() {
    for s in secrets() {
        let (text, a, err) = tainted(&s).both();
        absent(&s, &text);
        absent(&s, &a.to_string());
        absent(&s, &err);
        assert_eq!((a["checks"][2]["status"].clone(), a["checks"][2]["conclusion"].clone()), (json!("unknown"), json!("unknown")));
        assert!(text.contains("\ncheck 13: unknown unknown\n"), "{text}");
    }
}

#[test]
fn b4_a_failed_step_prints_its_number_not_its_name() {
    for s in secrets() {
        let (text, a, err) = tainted(&s).both();
        absent(&s, &text);
        absent(&s, &a.to_string());
        absent(&s, &err);
        assert_eq!(a["checks"][0]["failed_steps"], json!([2, 4]));
        assert!(text.contains("\n  failed steps (numbers): 2, 4\n"), "{text}");
    }
}

#[test]
fn b5_a_queued_job_counts_its_labels_and_prints_none() {
    for s in secrets() {
        let (text, a, err) = tainted(&s).both();
        absent(&s, &text);
        absent(&s, &a.to_string());
        absent(&s, &err);
        assert_eq!(a["checks"][1]["labels_asked"], 2);
        assert!(a["checks"][1].get("labels").is_none(), "{a}");
    }
}

#[test]
fn b6_an_idle_runner_is_counted_not_named() {
    for s in secrets() {
        let (text, a, err) = tainted(&s).both();
        absent(&s, &text);
        absent(&s, &a.to_string());
        absent(&s, &err);
        assert_eq!(
            a["checks"][1]["runners"],
            json!({"registered": 2, "online": 2, "idle": 1, "idle_runner_has_all_labels": true})
        );
        assert!(text.contains("2 online, 1 idle; an idle runner has them all: yes"), "{text}");
    }
}

#[test]
fn b9_the_job_url_is_built_not_copied() {
    let s = secrets()[3].clone();
    let (text, a, err) = tainted(&s).both();
    absent(&s, &err);
    assert_eq!(a["checks"][0]["url"], "https://github.com/o/r/actions/runs/5/job/11");
    for o in [text.as_str(), &a.to_string()] {
        assert!(!o.contains("example.invalid"), "{o}");
    }
}

#[test]
fn b10_b11_an_error_answer_from_github_is_not_echoed() {
    let tok = secrets()[3].clone();
    let body = format!("{{\"message\": \"Bad credentials {tok}\"}}");
    let runs = json!({"total_count": 2, "check_runs": [
        run(11, "unit", "completed", json!("failure")), run(12, "nix", "queued", Value::Null)]});
    // a job read that fails
    let w = World::new(4000, runs.clone(), job(), runners());
    w.fail("job.http", &body);
    let (text, a, err) = w.both();
    absent(&tok, &text);
    absent(&tok, &a.to_string());
    absent(&tok, &err);
    assert_eq!((a["checks"][0]["job_read"].clone(), a["checks"][1]["job_read"].clone()), (json!(false), json!(false)));
    assert!(text.contains("\n  job not read: the read failed\n"), "{text}");
    // a runners read that fails
    let w = World::new(4000, runs.clone(), job(), runners());
    w.fail("runners.http", &body);
    let (text, a, err) = w.both();
    absent(&tok, &text);
    absent(&tok, &a.to_string());
    absent(&tok, &err);
    assert_eq!(a["checks"][1]["runners_read"], false);
    assert!(text.contains("\n  asks for 2 label(s); runners not read: the read failed\n"), "{text}");
    // the check runs, and the rate limit
    for name in ["runs.http", "rate.http"] {
        let w = World::new(4000, runs.clone(), job(), runners());
        w.fail(name, &body);
        let (code, out, err) = w.cake(&["--github-repo", "o/r", "--head", HEAD]);
        assert_ne!(code, Some(0), "{name}: {out}");
        absent(&tok, &out);
        absent(&tok, &err);
        // A failed check-runs read names the path it asked for, so it echoes the repo and the
        // head the caller gave (not secret sources, by ruling); the rate limit echoes nothing.
        let said = match name {
            "runs.http" => format!(
                "Error: cake gh checks: GET /repos/o/r/commits/{HEAD}/check-runs?per_page=100 \
                 failed; nothing more was read"
            ),
            _ => "Error: cake gh checks: could not read GitHub's rate limit; nothing was sent".into(),
        };
        assert_eq!(err.lines().next(), Some(said.as_str()), "{name}: {err}");
    }
}

#[test]
fn b15_an_answer_of_the_wrong_shape_reads_as_no_checks_and_prints_none_of_it() {
    let tok = secrets()[3].clone();
    let shapes = [
        format!("not json {tok}"),
        json!(tok).to_string(),
        json!({"total_count": tok, "check_runs": tok}).to_string(),
        json!({"total_count": [tok], "check_runs": [tok]}).to_string(),
    ];
    for body in shapes {
        let w = World::new(4000, json!({}), job(), runners());
        std::fs::write(w.path().join("runs.http"), format!("HTTP/2.0 200 OK\n\n{body}")).unwrap();
        let (text, a, err) = w.both();
        for o in [text.as_str(), &a.to_string(), err.as_str()] {
            absent(&tok, o);
        }
        // a list whose entries are not check runs gives entries with nothing read from them
        let checks = a["checks"].as_array().expect("checks is a list");
        assert!(
            checks.iter().all(|c| c["id"].is_null()
                && c["status"].is_null()
                && c["conclusion"].is_null()),
            "{body}: {checks:?}"
        );
        assert_eq!(a["total_count"], Value::Null, "{body}");
        assert!(text.starts_with(&format!("head {HEAD}: null check run(s)\n")), "{text}");
        assert!(w.calls().iter().all(|c| !c.contains("actions/")), "{:?}", w.calls());
    }
}

#[test]
fn b12_b13_b14_a_bad_flag_value_is_not_echoed() {
    let tok = secrets()[3].clone();
    let w = World::new(4000, json!({}), json!({}), json!({}));
    let repo_with = format!("o/r?token={tok}");
    for args in [
        vec!["--github-repo", tok.as_str(), "--head", HEAD],
        vec!["--github-repo", repo_with.as_str(), "--head", HEAD],
        vec!["--github-repo", "o/r", "--head", tok.as_str()],
        vec!["--github-repo", "o/r", "--head", HEAD, "--for", tok.as_str()],
    ] {
        let (code, out, err) = w.cake(&args);
        assert_ne!(code, Some(0), "{args:?}: {out}");
        absent(&tok, &err);
        absent(&tok, &out);
        assert!(err.contains("not echoed"), "{err}");
    }
    assert!(w.calls().is_empty(), "nothing was sent: {:?}", w.calls());
    let (code, out, err) = w.cake(&["--github-repo", "o/r", "--head", HEAD, "--github", tok.as_str()]);
    assert_ne!(code, Some(0), "{out}");
    absent(&tok, &err);
    absent(&tok, &out);
}

#[test]
fn a_background_read_at_the_reserve_is_refused_and_sends_nothing() {
    let runs = json!({"total_count": 1, "check_runs": [run(11, "unit", "completed", json!("failure"))]});
    let w = World::new(1500, runs, job(), json!({}));
    let (code, out, err) = w.cake(&["--github-repo", "o/r", "--head", HEAD]);
    assert_eq!((code, out.as_str()), (Some(75), ""), "{err}");
    assert!(err.contains("the shared GitHub budget is spent: wait: rest 1500 of 5000 left"), "{err}");
    assert!(err.contains("resets") && err.contains("nothing was sent"), "{err}");
    assert_eq!(w.calls().len(), 1, "only the rate limit was read: {:?}", w.calls());
    let (code, _, err) = w.cake(&["--github-repo", "o/r", "--head", HEAD, "--for", "key-run"]);
    assert_eq!(code, Some(0), "a key run reads inside the reserve: {err}");
}

/// The most REST requests one pass may send: the check runs, a job read for each of at most 10
/// jobs, the runners (`gh_checks::WORST_CASE`).
const WORST_CASE: u64 = 12;

#[test]
fn a_background_read_whose_worst_case_reaches_the_reserve_is_refused_and_sends_nothing() {
    let runs = json!({"total_count": 2, "check_runs": [
        run(11, "unit", "completed", json!("failure")), run(12, "lint", "completed", json!("failure"))]});
    let w = World::new(1500 + 1, runs.clone(), job(), json!({}));
    let (code, out, err) = w.cake(&["--github-repo", "o/r", "--head", HEAD]);
    assert_eq!((code, out.as_str()), (Some(75), ""), "{err}");
    assert!(err.contains("may send up to 12 REST requests") && err.contains("nothing was sent"), "{err}");
    assert_eq!(w.calls().len(), 1, "only the rate limit was read: {:?}", w.calls());
    let w = World::new(1500 + WORST_CASE, runs, job(), json!({}));
    let (code, _, err) = w.cake(&["--github-repo", "o/r", "--head", HEAD]);
    assert_eq!(code, Some(0), "the reserve plus the worst case is enough: {err}");
    let calls = w.calls();
    assert_eq!(calls.len(), 4, "the rate limit, the check runs, two jobs: {calls:?}");
}
