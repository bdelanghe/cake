//! `--github gh`: real GitHub through the GitHub CLI. These run a stand-in `gh` (a shell script
//! that records what it was given and answers as `gh api -i` does); nothing reaches GitHub.

use std::path::{Path, PathBuf};

use cake_gh::Request;
use cake_gh::client::{Client, Token, send_gh, send_gh_as};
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

/// A stand-in gh like [`fake_gh`] that also writes the token variables it was started with:
/// `GH_TOKEN|GITHUB_TOKEN|GH_ENTERPRISE_TOKEN|GITHUB_ENTERPRISE_TOKEN|GH_HOST`.
fn fake_gh_env(dir: &Path, reply: &str) -> PathBuf {
    let p = dir.join("gh");
    std::fs::write(dir.join("reply"), reply).unwrap();
    std::fs::write(
        &p,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{d}/argv'\ncat > '{d}/stdin'\n\
             printf '%s|%s|%s|%s|%s' \"$GH_TOKEN\" \"$GITHUB_TOKEN\" \"$GH_ENTERPRISE_TOKEN\" \"$GITHUB_ENTERPRISE_TOKEN\" \"$GH_HOST\" > '{d}/env'\n\
             cat '{d}/reply'\n",
            d = dir.display()
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p
}

/// A client's token reaches gh as its `GH_TOKEN` and nowhere else (not an argument, not the
/// body), with no other token beside it, and gh is pointed at github.com whatever `GH_HOST` the
/// caller has.
#[test]
fn a_token_goes_to_github_com_alone_in_ghs_environment() {
    let d = tempfile::tempdir().unwrap();
    let gh = fake_gh_env(d.path(), "HTTP/2.0 201 Created\n\n{\"number\":7}");
    let tok = Token::new("tok-declared");
    let (st, _) = send_gh_as(
        gh.to_str().unwrap(),
        &req("POST", "/repos/o/r/pulls", json!({"head": "h"})),
        Some(&tok),
    )
    .unwrap();
    assert_eq!(st, 201);
    let read = |f: &str| std::fs::read_to_string(d.path().join(f)).unwrap();
    assert_eq!(read("env"), "tok-declared||||github.com");
    assert_eq!(
        read("argv"),
        "api\n-X\nPOST\nrepos/o/r/pulls\n--hostname\ngithub.com\n-i\n--input\n-\n"
    );
    assert!(!read("argv").contains("tok-declared") && !read("stdin").contains("tok-declared"));
    // graphql too
    send_gh_as(
        gh.to_str().unwrap(),
        &req("POST", "/graphql", json!({"query": "q"})),
        Some(&tok),
    )
    .unwrap();
    assert_eq!(read("argv"), "api\ngraphql\n--hostname\ngithub.com\n-i\n--input\n-\n");
}

/// With a token, a path that would take gh to another host is refused and gh never starts.
#[test]
fn a_token_is_never_sent_to_a_url_of_the_requests_own() {
    let d = tempfile::tempdir().unwrap();
    let gh = fake_gh_env(d.path(), "HTTP/2.0 200 OK\n\n{}");
    let tok = Token::new("tok-declared");
    for path in [
        "https://example.invalid/x",
        "//example.invalid/x",
        "/https://example.invalid/x",
        "repos/o/r",
    ] {
        let e = send_gh_as(
            gh.to_str().unwrap(),
            &req("GET", path, Value::Null),
            Some(&tok),
        )
        .unwrap_err();
        let said = format!("{e:#}");
        assert!(said.contains("github.com only"), "{path}: {said}");
        assert!(!said.contains("tok-declared"), "{said}");
        assert!(!d.path().join("argv").exists(), "{path}: gh was started");
    }
}

/// Without a token nothing changes: gh is not told which host, and no token is set for it.
#[test]
fn without_a_token_gh_decides_as_before() {
    let d = tempfile::tempdir().unwrap();
    let gh = fake_gh_env(d.path(), "HTTP/2.0 200 OK\n\n[]");
    send_gh_as(
        gh.to_str().unwrap(),
        &req("GET", "/repos/o/r/pulls", Value::Null),
        None,
    )
    .unwrap();
    let argv = std::fs::read_to_string(d.path().join("argv")).unwrap();
    assert_eq!(argv, "api\n-X\nGET\nrepos/o/r/pulls\n-i\n");
}

/// A token belongs to a client that sends through gh; a loopback fakehub is never given one,
/// and a client's `Debug` shows nothing of its token.
#[test]
fn a_client_with_a_token_is_for_github_through_gh_only() {
    let e = Client::with_token("http://127.0.0.1:9", Token::new("tok-x")).unwrap_err();
    assert!(format!("{e:#}").contains("github.com only"), "{e:#}");
    let c = Client::with_token("gh", Token::new("tok-x")).unwrap();
    let shown = format!("{c:?}");
    assert!(!shown.contains("tok-x") && shown.contains("Token(***)"), "{shown}");
}
