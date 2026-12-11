//! `cake hub gh-config`: dry by default, writes with --apply, and --check says whether a hub
//! answers where the config points.

use std::io::{Read, Write};
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::Command;

fn cake(state: &Path, args: &[&str]) -> (i32, String, String) {
    let o = Command::new(env!("CARGO_BIN_EXE_cake"))
        .env("XDG_STATE_HOME", state)
        .env("HOME", state.join("home"))
        .args(["hub", "gh-config"])
        .args(args)
        .output()
        .unwrap();
    (
        o.status.code().unwrap_or(-1),
        String::from_utf8(o.stdout).unwrap(),
        String::from_utf8(o.stderr).unwrap(),
    )
}

#[test]
fn without_apply_it_writes_nothing_and_ends_with_the_apply_line() {
    let t = tempfile::tempdir().unwrap();
    let d = t.path().join("gh");
    let ds = d.to_str().unwrap();
    let (code, out, err) = cake(t.path(), &["--dir", ds]);
    assert_eq!(code, 0, "{out}{err}");
    let sock = t.path().join("cake-hub/github.sock");
    let sock = sock.to_str().unwrap();
    assert!(out.starts_with(&format!("would write {ds}/config.yml (new,")), "{out}");
    assert!(out.contains(&format!("  http_unix_socket: {sock}\n")), "the default socket is the hub's: {out}");
    assert!(out.contains(&format!("GH_CONFIG_DIR={ds} ")), "{out}");
    assert_eq!(
        out.lines().last().unwrap(),
        format!("cake hub gh-config --dir {ds} --socket {sock} --apply")
    );
    assert!(!d.exists(), "a dry run makes nothing");
}

#[test]
fn with_apply_it_writes_the_socket_and_prints_the_env_line() {
    let t = tempfile::tempdir().unwrap();
    let d = t.path().join("gh");
    let ds = d.to_str().unwrap();
    let (code, out, err) = cake(t.path(), &["--dir", ds, "--socket", "/run/hub/github.sock", "--apply"]);
    assert_eq!(code, 0, "{out}{err}");
    assert_eq!(
        out,
        format!("wrote {ds}/config.yml: http_unix_socket: /run/hub/github.sock\nGH_CONFIG_DIR={ds}\n")
    );
    assert_eq!(
        std::fs::read_to_string(d.join("config.yml")).unwrap(),
        "http_unix_socket: /run/hub/github.sock\n"
    );
    let (code, out, _) = cake(t.path(), &["--dir", ds, "--socket", "/run/hub/github.sock"]);
    assert_eq!(code, 0);
    assert!(out.starts_with("already: "), "{out}");
}

#[test]
fn a_dir_with_sign_ins_is_refused_and_left_alone() {
    let t = tempfile::tempdir().unwrap();
    let d = t.path().join("gh");
    std::fs::create_dir(&d).unwrap();
    std::fs::write(d.join("hosts.yml"), "github.com:\n  user: me\n").unwrap();
    std::fs::write(d.join("config.yml"), "editor: vim\n").unwrap();
    let (code, out, err) = cake(t.path(), &["--dir", d.to_str().unwrap(), "--apply"]);
    assert_ne!(code, 0, "{out}");
    assert!(err.contains("holds hosts.yml"), "{err}");
    assert_eq!(std::fs::read_to_string(d.join("config.yml")).unwrap(), "editor: vim\n");
}

#[test]
fn the_dry_run_refuses_a_dir_open_to_others_as_apply_would_even_when_the_file_is_already_so() {
    use std::os::unix::fs::PermissionsExt;
    let t = tempfile::tempdir().unwrap();
    let d = t.path().join("gh");
    let ds = d.to_str().unwrap();
    let (code, out, err) = cake(t.path(), &["--dir", ds, "--socket", "/run/hub/github.sock", "--apply"]);
    assert_eq!(code, 0, "{out}{err}");
    std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o755)).unwrap();
    for args in [&["--dir", ds][..], &["--dir", ds, "--socket", "/run/hub/other.sock"][..]] {
        let (code, out, err) = cake(t.path(), args);
        assert_ne!(code, 0, "{out}");
        assert!(!out.contains("would write") && !out.starts_with("already"), "{out}");
        assert!(err.contains("open to group or others"), "{err}");
    }
    let (code, out, err) = cake(t.path(), &["--dir", ds, "--socket", "/run/hub/github.sock"]);
    assert_ne!(code, 0, "the file already names the socket, and is still not called fine: {out}");
    assert!(err.contains("open to group or others"), "{err}");
}

#[test]
fn check_exits_1_with_why_when_no_hub_answers_and_0_when_one_does() {
    let t = tempfile::tempdir().unwrap();
    let d = t.path().join("gh");
    let ds = d.to_str().unwrap();
    let sock = t.path().join("h.sock");
    let ss = sock.to_str().unwrap();
    let (code, out, _) = cake(t.path(), &["--dir", ds, "--check"]);
    assert_eq!(code, 1, "{out}");
    assert!(out.starts_with("no: ") && out.contains("has no config.yml"), "{out}");

    cake(t.path(), &["--dir", ds, "--socket", ss, "--apply"]);
    let (code, out, _) = cake(t.path(), &["--dir", ds, "--check"]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("nothing answers there"), "{out}");

    // a stand-in hub: one answer to GET /_cake/spend
    let l = UnixListener::bind(&sock).unwrap();
    let server = std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        let mut seen = Vec::new();
        let mut b = [0u8; 1024];
        while !seen.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = s.read(&mut b).unwrap();
            if n == 0 {
                break;
            }
            seen.extend_from_slice(&b[..n]);
        }
        s.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 3\r\n\r\n{}\n")
            .unwrap();
        String::from_utf8(seen).unwrap()
    });
    let (code, out, err) = cake(t.path(), &["--dir", ds, "--check"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.starts_with(&format!("ok: gh run with GH_CONFIG_DIR={ds} goes through {ss}")), "{out}");
    assert!(server.join().unwrap().starts_with("GET /_cake/spend "));
}
