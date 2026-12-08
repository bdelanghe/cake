//! `--github gh`: real GitHub through the GitHub CLI. These run a stand-in `gh` (a shell script
//! that records what it was given and answers as `gh api -i` does); nothing reaches GitHub.

use std::path::{Path, PathBuf};

use cake_gh::Request;
use cake_gh::client::{send_gh, send_gh_as};
use serde_json::{Value, json};

/// A stand-in gh in `dir` that writes its argv and stdin there and prints `reply`.
fn fake_gh(dir: &Path, reply: &str) -> PathBuf {
    let p = dir.join("gh");
    std::fs::write(dir.join("reply"), reply).unwrap();
    std::fs::write(
        &p,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{d}/argv'\ncat > '{d}/stdin'\ncat '{d}/reply'\n",
            d = dir.display()
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p
}

fn req(method: &str, path: &str, body: Value) -> Request {
    Request {
        method: method.into(),
        path: path.into(),
        body,
        slice: None,
    }
}

#[test]
fn a_rest_request_goes_through_gh_api_with_its_body_on_stdin_and_the_status_from_the_status_line() {
    let d = tempfile::tempdir().unwrap();
    let gh = fake_gh(
        d.path(),
        "HTTP/2.0 201 Created\r\nContent-Type: application/json\r\n\r\n{\"number\":7}",
    );
    let (st, v) = send_gh(
        gh.to_str().unwrap(),
        &req(
            "POST",
            "/repos/o/r/pulls",
            json!({"head": "h", "base": "main"}),
        ),
    )
    .unwrap();
    assert_eq!((st, &v["number"]), (201, &json!(7)));
    let argv = std::fs::read_to_string(d.path().join("argv")).unwrap();
    assert_eq!(argv, "api\n-X\nPOST\nrepos/o/r/pulls\n-i\n--input\n-\n");
    let stdin = std::fs::read_to_string(d.path().join("stdin")).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&stdin).unwrap()["head"], "h");
    // no token on the command line or in the body: gh holds it
    assert!(!argv.contains("token") && !stdin.contains("token"));
}

#[test]
fn graphql_goes_to_gh_api_graphql_and_a_get_has_no_input() {
    let d = tempfile::tempdir().unwrap();
    let gh = fake_gh(d.path(), "HTTP/2.0 200 OK\n\n{\"data\":{}}");
    send_gh(
        gh.to_str().unwrap(),
        &req("POST", "/graphql", json!({"query": "q"})),
    )
    .unwrap();
    let argv = std::fs::read_to_string(d.path().join("argv")).unwrap();
    assert_eq!(argv, "api\ngraphql\n-i\n--input\n-\n");
    send_gh(
        gh.to_str().unwrap(),
        &req("GET", "/repos/o/r/stacks?pull_request=1", Value::Null),
    )
    .unwrap();
    let argv = std::fs::read_to_string(d.path().join("argv")).unwrap();
    assert_eq!(argv, "api\n-X\nGET\nrepos/o/r/stacks?pull_request=1\n-i\n");
}

#[test]
fn a_404_is_an_answer_and_no_status_line_is_an_error() {
    let d = tempfile::tempdir().unwrap();
    let gh = fake_gh(
        d.path(),
        "HTTP/2.0 404 Not Found\n\n{\"message\":\"Branch not found\"}",
    );
    let (st, _) = send_gh(
        gh.to_str().unwrap(),
        &req("GET", "/repos/o/r/branches/x", Value::Null),
    )
    .unwrap();
    assert_eq!(st, 404);
    let gh = fake_gh(d.path(), "gh: not logged in");
    assert!(send_gh(gh.to_str().unwrap(), &req("GET", "/user", Value::Null)).is_err());
}

/// A token to act with reaches gh as its `GH_TOKEN`, with no `GITHUB_TOKEN` beside it, and is
/// never an argument or part of the body.
#[test]
fn a_token_to_act_with_is_in_ghs_environment_only() {
    let d = tempfile::tempdir().unwrap();
    let gh = d.path().join("gh");
    std::fs::write(
        &gh,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{d}/argv'\ncat > '{d}/stdin'\nprintf '%s|%s' \"$GH_TOKEN\" \"$GITHUB_TOKEN\" > '{d}/env'\nprintf 'HTTP/2.0 200 OK\\n\\n[]'\n",
            d = d.path().display()
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let (st, _) = send_gh_as(
        gh.to_str().unwrap(),
        &req("POST", "/repos/o/r/pulls", json!({"head": "h"})),
        Some("tok-declared"),
    )
    .unwrap();
    assert_eq!(st, 200);
    let read = |f: &str| std::fs::read_to_string(d.path().join(f)).unwrap();
    assert_eq!(read("env"), "tok-declared|");
    assert!(!read("argv").contains("tok-declared") && !read("stdin").contains("tok-declared"));
}
