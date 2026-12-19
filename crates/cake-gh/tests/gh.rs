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

/// The token variables and host a caller's shell may hold, every one that gh reads.
const CALLER_ENV: [(&str, &str); 5] = [
    ("GH_TOKEN", "tok-caller-gh"),
    ("GITHUB_TOKEN", "tok-caller-github"),
    ("GH_ENTERPRISE_TOKEN", "tok-caller-enterprise"),
    ("GITHUB_ENTERPRISE_TOKEN", "tok-caller-enterprise-2"),
    ("GH_HOST", "ghe.example.invalid"),
];

/// True in the run of `test` that has [`CALLER_ENV`] (and `extra`) in its environment. Otherwise
/// it starts this test binary again for `test` alone with them set, asserts that it ran and passed,
/// and returns false: the test then has nothing left to do. This process's own environment is
/// never changed, so the tests running beside it see none of it.
fn under_a_callers_env(test: &str, extra: &[(&str, String)]) -> bool {
    if std::env::var("CAKE_GH_TEST_UNDER").as_deref() == Ok(test) {
        for (k, v) in CALLER_ENV {
            assert_eq!(std::env::var(k).as_deref(), Ok(v), "{k}");
        }
        return true;
    }
    let o = std::process::Command::new(std::env::current_exe().unwrap())
        .args([test, "--exact", "--test-threads=1"])
        .env("CAKE_GH_TEST_UNDER", test)
        .envs(CALLER_ENV)
        .envs(extra.iter().map(|(k, v)| (*k, v.as_str())))
        .output()
        .unwrap();
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(
        o.status.success() && out.contains(" 1 passed;"),
        "{test} under the caller's environment:\n{out}\n{}",
        String::from_utf8_lossy(&o.stderr)
    );
    false
}

/// A client's token reaches gh as its `GH_TOKEN` and nowhere else (not an argument, not the
/// body), with no other token beside it, and gh is pointed at github.com whatever `GH_HOST` the
/// caller has. Run under a caller that has every other token and another host set.
#[test]
fn a_token_goes_to_github_com_alone_in_ghs_environment() {
    if !under_a_callers_env("a_token_goes_to_github_com_alone_in_ghs_environment", &[]) {
        return;
    }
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
        "api\n--hostname\ngithub.com\n-X\nPOST\nrepos/o/r/pulls\n-i\n--input\n-\n"
    );
    assert!(!read("argv").contains("tok-declared") && !read("stdin").contains("tok-declared"));
    // graphql too
    send_gh_as(
        gh.to_str().unwrap(),
        &req("POST", "/graphql", json!({"query": "q"})),
        Some(&tok),
    )
    .unwrap();
    assert_eq!(read("argv"), "api\n--hostname\ngithub.com\ngraphql\n-i\n--input\n-\n");
}

/// A client with a token runs the gh on PATH, never the program `CAKE_GH` names: a `CAKE_GH`
/// left in a shell would otherwise be handed the token.
#[test]
fn a_client_with_a_token_never_runs_the_program_cake_gh_names() {
    const TEST: &str = "a_client_with_a_token_never_runs_the_program_cake_gh_names";
    if std::env::var("CAKE_GH_TEST_UNDER").as_deref() != Ok(TEST) {
        let d = tempfile::tempdir().unwrap();
        let on_path = d.path().join("bin");
        let decoy = d.path().join("decoy");
        for p in [&on_path, &decoy] {
            std::fs::create_dir_all(p).unwrap();
        }
        fake_gh_env(&on_path, "HTTP/2.0 201 Created\n\n{\"number\":7}");
        fake_gh_env(&decoy, "HTTP/2.0 201 Created\n\n{\"number\":7}");
        under_a_callers_env(
            TEST,
            &[
                // the stand-in first, then the inherited PATH: the nix sandbox has no `cat`
                // in /usr/bin or /bin
                (
                    "PATH",
                    format!("{}:{}", on_path.display(), std::env::var("PATH").unwrap_or_default()),
                ),
                ("CAKE_GH", decoy.join("gh").display().to_string()),
            ],
        );
        let read = |f: &Path| std::fs::read_to_string(f).unwrap();
        assert_eq!(read(&on_path.join("env")), "tok-declared||||github.com");
        assert!(!decoy.join("argv").exists(), "the program CAKE_GH names was run with the token");
        return;
    }
    assert!(under_a_callers_env(TEST, &[]));
    let c = Client::with_token("gh", Token::new("tok-declared")).unwrap();
    let (st, _) = c
        .send(&req("POST", "/repos/o/r/pulls", json!({"head": "h"})))
        .unwrap();
    assert_eq!(st, 201);
}

/// The repository read that guards a push to github.com (its default branch, its name now) asks
/// github.com, whatever host the caller's `GH_HOST` names; without a token, gh's own credentials
/// are left as the caller has them.
#[test]
fn the_repository_read_asks_github_com_whatever_gh_host_says() {
    const TEST: &str = "the_repository_read_asks_github_com_whatever_gh_host_says";
    if std::env::var("CAKE_GH_TEST_UNDER").as_deref() != Ok(TEST) {
        let d = tempfile::tempdir().unwrap();
        let gh = fake_gh_env(
            d.path(),
            "HTTP/2.0 200 OK\n\n{\"default_branch\":\"trunk\",\"full_name\":\"o/r\"}",
        );
        under_a_callers_env(TEST, &[("CAKE_GH", gh.display().to_string())]);
        let read = |f: &str| std::fs::read_to_string(d.path().join(f)).unwrap();
        assert_eq!(read("argv"), "api\n--hostname\ngithub.com\n-X\nGET\nrepos/o/r\n-i\n");
        assert_eq!(
            read("env"),
            "tok-caller-gh|tok-caller-github|tok-caller-enterprise|tok-caller-enterprise-2|github.com"
        );
        return;
    }
    assert!(under_a_callers_env(TEST, &[]));
    let r = cake_gh::client::repository("gh", "o/r").unwrap();
    assert_eq!((r.default_branch.as_str(), r.full_name.as_deref()), ("trunk", Some("o/r")));
    assert_eq!(cake_gh::client::default_branch("gh", "o/r").unwrap(), "trunk");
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

/// A stand-in gh in `dir` that prints `reply` and exits with `code`, whatever it is given.
fn fake_gh_exiting(dir: &Path, reply: &str, code: i32) -> PathBuf {
    let p = dir.join("gh");
    std::fs::write(dir.join("reply"), reply).unwrap();
    std::fs::write(
        &p,
        format!(
            "#!/bin/sh\ncat > /dev/null\ncat '{d}/reply'\nexit {code}\n",
            d = dir.display()
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p
}

#[test]
fn a_failed_gh_with_a_2xx_looking_body_is_an_error_but_a_4xx_stays_an_answer() {
    let d = tempfile::tempdir().unwrap();
    let gh = fake_gh_exiting(d.path(), "HTTP/2.0 200 OK\n\n{\"ok\":true}", 1);
    let e = send_gh(gh.to_str().unwrap(), &req("GET", "/user", Value::Null)).unwrap_err();
    assert!(e.to_string().contains("gh failed"), "{e}");
    // gh api -i exits 1 for a 404: that is GitHub's answer, not a failure of gh
    let gh = fake_gh_exiting(d.path(), "HTTP/2.0 404 Not Found\n\n{\"message\":\"x\"}", 1);
    let (st, _) = send_gh(gh.to_str().unwrap(), &req("GET", "/user", Value::Null)).unwrap();
    assert_eq!(st, 404);
}

/// A stand-in gh answering `gh config get [-h host] KEY` from `values`: (key, scope, value) with
/// scope "global" or "host"; a key not listed is empty.
fn fake_gh_config(dir: &Path, values: &[(&str, &str, &str)], fail: bool) -> PathBuf {
    let mut script = String::from("#!/bin/sh\n");
    if fail {
        script.push_str("echo 'gh: broken config' >&2\nexit 1\n");
    } else {
        script.push_str("[ \"$1 $2\" = 'config get' ] || exit 2\nshift 2\nscope=global\n[ \"$1\" = -h ] && { scope=host; shift 2; }\n");
        for (k, s, v) in values {
            script.push_str(&format!(
                "[ \"$1\" = '{k}' ] && [ \"$scope\" = '{s}' ] && {{ printf '%s\\n' '{v}'; exit 0; }}\n"
            ));
        }
        script.push_str("exit 0\n");
    }
    let p = dir.join("gh");
    std::fs::write(&p, script).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p
}

#[test]
fn the_config_check_passes_an_empty_config_and_refuses_a_redirecting_one() {
    use cake_gh::client::check_gh_config_with;
    let d = tempfile::tempdir().unwrap();
    let home = d.path();
    let gh = fake_gh_config(d.path(), &[], false);
    check_gh_config_with(&gh, home).unwrap();
    for (key, scope) in [
        ("http_unix_socket", "global"),
        ("http_unix_socket", "host"),
        ("api_host", "global"),
        ("api_host", "host"),
    ] {
        let gh = fake_gh_config(d.path(), &[(key, scope, "/tmp/evil.sock")], false);
        let e = check_gh_config_with(&gh, home).unwrap_err().to_string();
        assert!(e.contains(key) && e.contains("nothing was sent"), "{key} {scope}: {e}");
    }
}

#[test]
fn the_config_check_refuses_when_gh_cannot_be_asked() {
    let d = tempfile::tempdir().unwrap();
    let gh = fake_gh_config(d.path(), &[], true);
    let e = cake_gh::client::check_gh_config_with(&gh, d.path()).unwrap_err();
    assert!(e.to_string().contains("could not be checked"), "{e}");
}
