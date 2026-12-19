//! `cake gh checks`: why a commit's checks failed or wait, read only under `cake budget`'s rule.
//! Offline: a stand-in gh (CAKE_GH) that records each call.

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
    /// `check-runs` (`runs`), a job's `logs` (`log`, as text), `actions/jobs/<id>` (`job`) and
    /// `actions/runners` (`runners`). Every call is a line in `calls`.
    fn new(rest: u64, runs: Value, log: &str, job: Value, runners: Value) -> World {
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
        ok("log.http", log.to_string());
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
                 */logs*) cat \"$d/log.http\" ;;\n\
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
}

fn run(id: u64, name: &str, status: &str, conclusion: Value) -> Value {
    json!({"id": id, "name": name, "status": status, "conclusion": conclusion, "app": {"slug": "github-actions"},
           "html_url": format!("https://github.com/o/r/actions/runs/5/job/{id}")})
}

const LOG: &str = "2026-12-19T04:25:00.1000000Z Run cargo nextest run\n\
2026-12-19T04:25:01.0000000Z         FAIL [   0.004s] cake::gh_checks a_test\n\
2026-12-19T04:25:01.0000000Z thread 'a_test' panicked at src/x.rs:1:1:\n\
2026-12-19T04:25:01.0000000Z   left: 1\n\
2026-12-19T04:25:01.0000000Z  right: 2\n\
2026-12-19T04:25:02.0000000Z ##[error]Process completed with exit code 100.\n";

/// A failed job's JSON: its URL, a step that passed and the step that failed.
fn failed_job(id: u64) -> Value {
    json!({"id": id, "status": "completed", "conclusion": "failure",
           "html_url": format!("https://github.com/o/r/actions/runs/5/job/{id}"),
           "steps": [{"name": "Set up job", "conclusion": "success"},
                     {"name": "Run cargo nextest run", "conclusion": "failure"}]})
}

#[test]
fn a_failed_job_gives_its_failing_tests_panic_locations_failed_steps_and_url_and_no_log_text() {
    let runs = json!({"total_count": 2, "check_runs": [
        run(11, "unit", "completed", json!("failure")), run(12, "test", "completed", json!("success"))]});
    let w = World::new(4000, runs, LOG, failed_job(11), json!({}));
    let (code, out, err) = w.cake(&["--github-repo", "o/r", "--head", HEAD, "--json"]);
    assert_eq!(code, Some(0), "{err}");
    let calls = w.calls();
    assert!(calls[0].contains("rate_limit"), "the budget is read first: {calls:?}");
    assert!(calls[1].contains(&format!("repos/o/r/commits/{HEAD}/check-runs")), "{calls:?}");
    assert!(calls[2].contains("repos/o/r/actions/jobs/11 "), "the job, for its steps: {calls:?}");
    assert!(calls[3].contains("repos/o/r/actions/jobs/11/logs"), "{calls:?}");
    assert_eq!(calls.len(), 4, "only the failed job is read: {calls:?}");
    let a: Value = serde_json::from_str(&out).unwrap();
    let unit = &a["checks"][0];
    assert_eq!(unit["url"], "https://github.com/o/r/actions/runs/5/job/11");
    assert_eq!(unit["failing_tests"], json!(["cake::gh_checks a_test"]));
    assert_eq!(unit["panics"], json!([{"path": "src/x.rs", "line": 1, "column": 1}]));
    assert_eq!(unit["failed_steps"], json!(["Run cargo nextest run"]));
    assert_eq!(unit["log_url"], "https://github.com/o/r/actions/runs/5/job/11");
    assert_eq!(unit["log"], Value::Null, "no log lines: {unit}");
    assert!(a["log_text"].as_str().unwrap().starts_with("cake prints no log text"), "{a}");
    let test = &a["checks"][1];
    assert_eq!((test["conclusion"].clone(), test["failing_tests"].clone()), (json!("success"), Value::Null));
    let (code, text, err) = w.cake(&["--github-repo", "o/r", "--head", HEAD]);
    assert_eq!(code, Some(0), "{err}");
    assert!(text.contains("  failed steps: Run cargo nextest run"), "{text}");
    assert!(text.contains("  failing tests: cake::gh_checks a_test"), "{text}");
    assert!(text.contains("  panicked at: src/x.rs:1:1"), "{text}");
    assert!(text.contains("  full log: https://github.com/o/r/actions/runs/5/job/11"), "{text}");
    let note = "cake prints no log text, only test names, panic locations, step names and the job URL";
    assert!(text.contains(note), "{text}");
    for o in [&out, &text] {
        assert!(!o.contains("left:") && !o.contains("exit code 100") && !o.contains("thread '"), "{o}");
    }
}

#[test]
fn a_queued_job_says_the_labels_it_asks_and_whether_a_runner_is_idle() {
    let runs = json!({"total_count": 1, "check_runs": [run(13, "nix", "queued", Value::Null)]});
    let job = json!({"id": 13, "status": "queued", "labels": ["self-hosted", "linux"]});
    let runners = json!({"total_count": 3, "runners": [
        {"name": "a", "status": "online", "busy": true, "labels": [{"name": "self-hosted"}, {"name": "Linux"}]},
        {"name": "b", "status": "offline", "busy": false, "labels": [{"name": "self-hosted"}, {"name": "linux"}]},
        {"name": "c", "status": "online", "busy": false, "labels": [{"name": "self-hosted"}, {"name": "macOS"}]}]});
    let w = World::new(4000, runs, "", job, runners);
    let (code, out, err) = w.cake(&["--github-repo", "o/r", "--head", HEAD, "--json"]);
    assert_eq!(code, Some(0), "{err}");
    let a: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(a["checks"][0]["labels"], json!(["self-hosted", "linux"]));
    assert_eq!(a["checks"][0]["runners"], json!({"registered": 2, "online": 1, "idle": []}));
    let calls = w.calls();
    assert!(calls.iter().any(|c| c.contains("repos/o/r/actions/jobs/13 ")), "{calls:?}");
    assert_eq!(calls.iter().filter(|c| c.contains("actions/runners")).count(), 1, "{calls:?}");
    assert!(!calls.iter().any(|c| c.contains("/logs")), "a queued job has no log to read: {calls:?}");
    let (code, out, err) = w.cake(&["--github-repo", "o/r", "--head", HEAD]);
    assert_eq!(code, Some(0), "{err}");
    assert!(out.contains("nix: queued - https://github.com/o/r/actions/runs/5/job/13"), "{out}");
    assert!(out.contains("asks for: self-hosted, linux; 2 registered runner(s) carry them, 1 online, idle: none"), "{out}");
}

#[test]
fn a_background_read_at_the_reserve_is_refused_and_sends_nothing() {
    let runs = json!({"total_count": 1, "check_runs": [run(11, "unit", "completed", json!("failure"))]});
    let w = World::new(1500, runs, LOG, json!({}), json!({}));
    let (code, out, err) = w.cake(&["--github-repo", "o/r", "--head", HEAD]);
    assert_eq!((code, out.as_str()), (Some(75), ""), "{err}");
    assert!(err.contains("the shared GitHub budget is spent: wait: rest 1500 of 5000 left"), "{err}");
    assert!(err.contains("resets") && err.contains("nothing was sent"), "{err}");
    assert_eq!(w.calls().len(), 1, "only the rate limit was read: {:?}", w.calls());
    let (code, _, err) = w.cake(&["--github-repo", "o/r", "--head", HEAD, "--for", "key-run"]);
    assert_eq!(code, Some(0), "a key run reads inside the reserve: {err}");
}

/// The most REST requests one pass may send: the check runs, a job and a log read for each of at
/// most 10 jobs, the runners (`gh_checks::WORST_CASE`).
const WORST_CASE: u64 = 22;

#[test]
fn a_background_read_whose_worst_case_reaches_the_reserve_is_refused_and_sends_nothing() {
    let runs = json!({"total_count": 2, "check_runs": [
        run(11, "unit", "completed", json!("failure")), run(12, "lint", "completed", json!("failure"))]});
    let w = World::new(1500 + 1, runs.clone(), LOG, failed_job(11), json!({}));
    let (code, out, err) = w.cake(&["--github-repo", "o/r", "--head", HEAD]);
    assert_eq!((code, out.as_str()), (Some(75), ""), "{err}");
    assert!(err.contains("may send up to 22 REST requests") && err.contains("nothing was sent"), "{err}");
    assert_eq!(w.calls().len(), 1, "only the rate limit was read: {:?}", w.calls());
    let w = World::new(1500 + WORST_CASE, runs, LOG, failed_job(11), json!({}));
    let (code, _, err) = w.cake(&["--github-repo", "o/r", "--head", HEAD]);
    assert_eq!(code, Some(0), "the reserve plus the worst case is enough: {err}");
    let calls = w.calls();
    assert_eq!(calls.len(), 6, "the rate limit, the check runs, two jobs and two logs: {calls:?}");
}

#[test]
fn no_secret_in_a_failed_jobs_log_reaches_the_text_or_the_json() {
    // built at run time, so no whole secret sits in the source
    let token = format!("gh{}_{}", "s", "Zx9".repeat(12));
    let asia = format!("AS{}{}", "IA", "QWERTY2345678901");
    let sesame = format!("{}{}", "open", "Sesame7");
    let tabbed = format!("{}{}", "tab", "Secret99");
    let userinfo = format!("{}{}", "s3cret", "pass");
    let log = format!(
        "2026-12-19T04:25:00.1000000Z Run deploy\n\
         2026-12-19T04:25:01.0000000Z GITHUB_TOKEN: {token}\n\
         2026-12-19T04:25:01.0000000Z AWS_ACCESS_KEY_ID={asia}\n\
         2026-12-19T04:25:01.0000000Z {{\"db\": {{\"password\": \"a\\\"b\\\" {sesame}\"}}}}\n\
         2026-12-19T04:25:01.0000000Z SECRET_KEY\t{tabbed}\n\
         2026-12-19T04:25:01.0000000Z fatal: could not read from https://deploy:{userinfo}@example.com/r.git\n\
         2026-12-19T04:25:02.0000000Z         FAIL [   0.004s] cake::deploy deploys_the_site\n\
         2026-12-19T04:25:02.0000000Z         FAIL [   0.004s] cake::deploy uses_{token}\n\
         2026-12-19T04:25:02.0000000Z         FAIL [   0.004s] cake::deploy {asia}\n\
         2026-12-19T04:25:02.0000000Z         FAIL [   0.004s] cake::deploy a_test\t{tabbed}\n\
         2026-12-19T04:25:02.0000000Z thread 'deploys_the_site' panicked at src/deploy.rs:42:9:\n\
         2026-12-19T04:25:02.0000000Z could not log in to https://deploy:{userinfo}@example.com with {sesame}\n"
    );
    let job = json!({"id": 11, "html_url": "https://github.com/o/r/actions/runs/5/job/11", "steps": [
        {"name": format!("deploy with {token}"), "conclusion": "failure"},
        {"name": format!("SECRET\t{tabbed}"), "conclusion": "failure"},
        {"name": "Run tests", "conclusion": "failure"}]});
    let runs = json!({"total_count": 1, "check_runs": [run(11, "deploy", "completed", json!("failure"))]});
    let w = World::new(4000, runs, &log, job, json!({}));
    let (code, out, err) = w.cake(&["--github-repo", "o/r", "--head", HEAD]);
    assert_eq!(code, Some(0), "{err}");
    let (code, json_out, err) = w.cake(&["--github-repo", "o/r", "--head", HEAD, "--json"]);
    assert_eq!(code, Some(0), "{err}");
    for o in [&out, &json_out] {
        for secret in [&token, &asia, &sesame, &tabbed, &userinfo] {
            assert!(!o.contains(secret.as_str()), "{secret} in {o}");
        }
        assert!(!o.contains("password") && !o.contains("SECRET") && !o.contains("@example.com"), "{o}");
        assert!(o.contains("cake::deploy deploys_the_site") && o.contains("src/deploy.rs"), "{o}");
    }
    assert!(out.contains("  failing tests: cake::deploy deploys_the_site\n"), "{out}");
    assert!(out.contains("  panicked at: src/deploy.rs:42:9\n"), "{out}");
    assert!(out.contains("  failed steps: Run tests\n"), "{out}");
    let a: Value = serde_json::from_str(&json_out).unwrap();
    assert_eq!(a["checks"][0]["failing_tests"], json!(["cake::deploy deploys_the_site"]));
    assert_eq!(a["checks"][0]["panics"], json!([{"path": "src/deploy.rs", "line": 42, "column": 9}]));
    assert_eq!(a["checks"][0]["failed_steps"], json!(["Run tests"]));
}

#[test]
fn a_head_that_is_not_a_full_sha_sends_nothing() {
    let w = World::new(4000, json!({}), "", json!({}), json!({}));
    let (code, _, err) = w.cake(&["--github-repo", "o/r", "--head", "main"]);
    assert_ne!(code, Some(0), "{err}");
    assert!(err.contains("full 40-hex SHA"), "{err}");
    assert!(w.calls().is_empty(), "nothing was run: {:?}", w.calls());
}
