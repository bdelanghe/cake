//! `cake budget` against a stand-in gh: what it prints, and how it exits.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

/// A stand-in gh that answers `api ... rate_limit -i` as GitHub does, with `rest` and `graphql`
/// requests left, and writes its arguments to `<dir>/args`.
fn gh(dir: &Path, rest: u64, graphql: u64) -> std::path::PathBuf {
    let p = dir.join("gh");
    std::fs::write(
        &p,
        format!(
            "#!/bin/sh\necho \"$*\" >> '{}/args'\ncat > /dev/null\n\
             printf 'HTTP/2.0 200 OK\\n\\n{{\"resources\":{{\"core\":{{\"limit\":5000,\"remaining\":{rest},\"reset\":1797002411}},\"graphql\":{{\"limit\":5000,\"remaining\":{graphql},\"reset\":1797002448}}}}}}'\n",
            dir.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p
}

fn budget(gh: &Path, extra: &[&str]) -> (bool, String) {
    let o = Command::new(env!("CARGO_BIN_EXE_cake"))
        .env("CAKE_GH", gh)
        .args(["budget", "--now", "1797001911"])
        .args(extra)
        .output()
        .unwrap();
    (o.status.success(), String::from_utf8(o.stdout).unwrap())
}

#[test]
fn with_room_left_it_says_ok_for_each_pool_and_reads_only_the_rate_limit() {
    let d = tempfile::tempdir().unwrap();
    let gh = gh(d.path(), 3519, 4768);
    let (ok, out) = budget(&gh, &[]);
    assert!(ok, "{out}");
    assert_eq!(
        out,
        "ok: rest 3519 of 5000 left, resets 15:20 UTC (in 9 min)\nok: graphql 4768 of 5000 left, resets 15:20 UTC (in 9 min)\n"
    );
    let args = std::fs::read_to_string(d.path().join("args")).unwrap();
    assert_eq!(args.lines().count(), 1, "one call: {args}");
    assert!(args.contains("rate_limit"), "{args}");
}

#[test]
fn under_the_reserve_a_background_caller_is_told_to_wait_and_a_key_run_is_not() {
    let d = tempfile::tempdir().unwrap();
    let gh = gh(d.path(), 900, 4768);
    let (ok, out) = budget(&gh, &[]);
    assert!(!ok, "a background caller under the reserve exits 1: {out}");
    assert!(
        out.starts_with("wait: rest 900 of 5000 left; the last 1500 are kept for runs under the owner's key; resets 15:20 UTC"),
        "{out}"
    );
    assert!(out.contains("ok: graphql 4768 of 5000 left"), "{out}");
    let (ok, out) = budget(&gh, &["--for", "key-run"]);
    assert!(ok, "{out}");
    assert!(out.starts_with("ok: rest 900 of 5000 left"), "{out}");
    let (ok, out) = budget(&gh, &["--for", "key-run", "--json"]);
    assert!(ok, "{out}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["for"], "key-run");
    assert_eq!(v["go"], true);
    assert_eq!(v["pools"][0]["name"], "rest");
    assert_eq!(v["pools"][0]["remaining"], 900);
    assert_eq!(v["pools"][0]["reserve"], 1500);
}

#[test]
fn a_pool_asked_about_alone_decides_alone() {
    let d = tempfile::tempdir().unwrap();
    let gh = gh(d.path(), 900, 4768);
    // a GraphQL reader is not held back by the REST pool
    let (ok, out) = budget(&gh, &["--pool", "graphql"]);
    assert!(ok, "{out}");
    assert_eq!(out, "ok: graphql 4768 of 5000 left, resets 15:20 UTC (in 9 min)\n");
    let (ok, out) = budget(&gh, &["--pool", "rest"]);
    assert!(!ok, "{out}");
    assert!(out.starts_with("wait: rest 900 of 5000 left"), "{out}");
    assert!(!out.contains("graphql"), "{out}");
}

#[test]
fn limits_that_cannot_be_read_exit_2_not_1() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("gh");
    std::fs::write(&p, "#!/bin/sh\necho 'gh: not logged in' >&2\nexit 4\n").unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    let o = Command::new(env!("CARGO_BIN_EXE_cake"))
        .env("CAKE_GH", &p)
        .args(["budget", "--now", "1797001911"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(2), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(String::from_utf8_lossy(&o.stderr).contains("could not read GitHub's limits"));
}

#[test]
fn with_cake_github_naming_a_hub_the_limits_are_read_from_it_and_no_gh_runs() {
    use std::io::{BufRead, BufReader, Write};
    let d = tempfile::tempdir().unwrap();
    // a gh that must not run: it leaves a mark and fails
    let p = d.path().join("gh");
    std::fs::write(&p, format!("#!/bin/sh\ntouch '{}/ran'\nexit 9\n", d.path().display())).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let hub = format!("http://{}", listener.local_addr().unwrap());
    let answer = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(&stream);
        let (mut first, mut line) = (String::new(), String::new());
        reader.read_line(&mut first).unwrap();
        loop {
            line.clear();
            if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                break;
            }
        }
        let body = r#"{"resources":{"core":{"limit":5000,"remaining":3519,"reset":1797002411},"graphql":{"limit":5000,"remaining":4768,"reset":1797002448}}}"#;
        write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        first
    });
    let o = Command::new(env!("CARGO_BIN_EXE_cake"))
        .env("CAKE_GH", &p)
        .env("CAKE_GITHUB", &hub)
        .env_remove("CAKE_HUB_KEY")
        .env_remove("CAKE_HUB_KEY_FILE")
        .args(["budget", "--now", "1797001911"])
        .output()
        .unwrap();
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(o.status.success(), "{out}{}", String::from_utf8_lossy(&o.stderr));
    assert!(out.starts_with("ok: rest 3519 of 5000 left"), "{out}");
    assert!(answer.join().unwrap().starts_with("GET /rate_limit "));
    assert!(!d.path().join("ran").exists(), "gh ran with a hub as the base");
}
