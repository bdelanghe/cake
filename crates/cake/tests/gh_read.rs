//! `cake gh read`: many pull requests in one query, sent only under `cake budget`'s rule.
//! Offline: a stand-in gh (CAKE_GH) that records each call.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::{Value, json};

/// Seconds before the pools below reset.
const NOW: &str = "1797001911";

struct World {
    dir: tempfile::TempDir,
}

impl World {
    /// A stand-in gh: `... rate_limit ...` answers `rate.http` (GitHub's answer with `graphql`
    /// points left, or a 500 when `graphql` is None); `api graphql` answers `reply.json` (its body
    /// saved as `body`); anything else prints `gh <args>`. Every call is a line in `calls`.
    fn new(reply: Value, graphql: Option<u64>) -> World {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        std::fs::write(d.join("reply.json"), reply.to_string()).unwrap();
        let rate = match graphql {
            Some(left) => format!(
                "HTTP/2.0 200 OK\n\n{}",
                json!({"resources": {
                    "core": {"limit": 5000, "remaining": 5000, "reset": 1_797_002_411u64},
                    "graphql": {"limit": 5000, "remaining": left, "reset": 1_797_002_448u64}}})
            ),
            None => "HTTP/2.0 500 Internal Server Error\n\n{\"message\":\"boom\"}".to_string(),
        };
        std::fs::write(d.join("rate.http"), rate).unwrap();
        let gh = d.join("gh");
        std::fs::write(
            &gh,
            format!(
                "#!/bin/sh\nd='{d}'\necho \"$*\" >> \"$d/calls\"\n\
                 case \"$*\" in\n\
                 *rate_limit*) cat > /dev/null; cat \"$d/rate.http\" ;;\n\
                 api\\ graphql*) cat > \"$d/body\"; printf 'HTTP/2.0 200 OK\\n\\n'; cat \"$d/reply.json\" ;;\n\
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

    fn queries(&self) -> usize {
        self.calls().iter().filter(|c| c.starts_with("api graphql")).count()
    }

    /// `cake gh <args[0]> --now NOW <rest>` with the stand-in gh; (status, stdout, stderr).
    fn cake(&self, args: &[&str]) -> (Option<i32>, String, String) {
        let o = Command::new(env!("CARGO_BIN_EXE_cake"))
            .current_dir(self.path())
            .env("CAKE_GH", self.path().join("gh"))
            .arg("gh")
            .arg(args[0])
            .args(["--now", NOW])
            .args(&args[1..])
            .stdin(Stdio::null())
            .output()
            .unwrap();
        (o.status.code(), String::from_utf8_lossy(&o.stdout).into(), String::from_utf8_lossy(&o.stderr).into())
    }
}

fn pr(n: u64, state: &str) -> Value {
    json!({"number": n, "url": format!("https://github.com/o/r/pull/{n}"), "state": state, "merged": state == "MERGED", "isDraft": false,
           "reviewDecision": null, "headRefName": format!("b{n}"), "headRefOid": "abc",
           "reviews": {"nodes": []}, "commits": {"nodes": [{"commit": {"statusCheckRollup": {"state": "SUCCESS"}}}]}})
}

fn reply() -> Value {
    json!({"data": {"rateLimit": {"cost": 1, "limit": 5000, "used": 3, "remaining": 4997, "resetAt": "2026-12-10T18:45:00Z"},
                    "repository": {"p0": pr(7, "MERGED"), "p1": pr(8, "OPEN"), "p2": pr(9, "CLOSED"), "h0": {"nodes": []}}}})
}

#[test]
fn many_pull_requests_are_read_in_one_query() {
    let w = World::new(reply(), Some(4000));
    let (code, out, err) =
        w.cake(&["read", "--github-repo", "o/r", "--pr", "7", "--pr", "8", "--pr", "9", "--head", "wip/x", "--json"]);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(w.queries(), 1, "one query for three pull requests and a branch: {:?}", w.calls());
    assert!(w.calls()[0].contains("rate_limit"), "the budget is read before the query: {:?}", w.calls());
    let body: Value = serde_json::from_str(&std::fs::read_to_string(w.path().join("body")).unwrap()).unwrap();
    assert!(body["query"].as_str().unwrap().contains("p2: pullRequest(number: 9)"), "{body}");
    let a: Value = serde_json::from_str(&out).unwrap();
    let states: Vec<&str> = a["prs"].as_array().unwrap().iter().map(|p| p["state"].as_str().unwrap()).collect();
    assert_eq!(states, ["MERGED", "OPEN", "CLOSED"]);
    assert_eq!(a["heads"], json!([{"head": "wip/x", "open": []}]));
}

#[test]
fn a_background_read_at_the_reserve_is_refused_and_sends_no_query() {
    let w = World::new(reply(), Some(1500));
    let (code, out, err) = w.cake(&["read", "--github-repo", "o/r", "--pr", "7"]);
    assert_eq!((code, out.as_str()), (Some(75), ""), "{err}");
    assert!(err.contains("the shared GitHub budget is spent: wait: graphql 1500 of 5000 left"), "{err}");
    assert!(err.contains("resets") && err.contains("nothing was sent"), "{err}");
    assert_eq!(w.queries(), 0, "the refused read sent nothing: {:?}", w.calls());
}

#[test]
fn a_key_run_reads_inside_the_reserve() {
    let w = World::new(reply(), Some(1500));
    let (code, _, err) = w.cake(&["read", "--github-repo", "o/r", "--pr", "7", "--for", "key-run"]);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(w.queries(), 1);
}

#[test]
fn a_rate_limit_that_cannot_be_read_sends_nothing() {
    let w = World::new(reply(), None);
    let (code, _, err) = w.cake(&["read", "--github-repo", "o/r", "--pr", "7"]);
    assert_ne!(code, Some(0), "{err}");
    assert!(err.contains("could not read GitHub's rate limit") && err.contains("nothing was sent"), "{err}");
    assert_eq!(w.queries(), 0, "{:?}", w.calls());
}

#[test]
fn there_is_no_gh_passthrough() {
    let w = World::new(reply(), Some(4000));
    let (code, _, err) = w.cake(&["call", "--", "api", "user"]);
    assert_ne!(code, Some(0), "{err}");
    assert!(err.contains("usage: cake gh read") && err.contains("there is no `cake gh call`"), "{err}");
    assert!(w.calls().is_empty(), "nothing was run: {:?}", w.calls());
}
