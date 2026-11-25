//! Case 1 of the toolpath fixes (2026-11-24): `qualifier.rs` -> pr/118-ci-hardening, a test that
//! fails closed under CI without a tool only a later slice's own hunk installs. In its own test
//! binary (its own process) because it adds a directory to `PATH` for the whole process: doing
//! that next to other tests that spawn `git` in the same binary (as tests/fix.rs does) would be
//! an environment race, since `cargo test` runs a binary's tests on separate threads by default.

use std::path::Path;
use std::process::Command;

use cake_core::cut::Cut;
use cake_core::fix::fix;

fn out(d: &Path, a: &[&str]) -> String {
    let o = Command::new("git")
        .arg("-C")
        .arg(d)
        .args(a)
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "{a:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8(o.stdout).unwrap().trim().to_string()
}

/// main: README; wip: one commit writing every `(path, content)` given.
fn repo(files: &[(&str, &str)]) -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    out(p, &["init", "-q", "-b", "main"]);
    out(p, &["config", "user.email", "me@x"]);
    out(p, &["config", "user.name", "me"]);
    std::fs::write(p.join("README"), "r\n").unwrap();
    out(p, &["add", "-A"]);
    out(p, &["commit", "-qm", "base"]);
    out(p, &["checkout", "-qb", "wip"]);
    for (f, t) in files {
        let path = p.join(f);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, t).unwrap();
    }
    out(p, &["add", "-A"]);
    out(p, &["commit", "-qm", "wip"]);
    d
}

/// Case 1 (qualifier.rs -> pr/118-ci-hardening): a test fails closed under CI without a tool
/// only a later slice's own hunk provides. `[meta] check_provides` names the owner; the check
/// runs with the tool hidden from `PATH` for a slice whose chain lacks it, so a candidate move is
/// only accepted once the moved slice's tree no longer trips the masked check.
#[test]
fn a_test_that_needs_a_tool_only_a_later_slice_provides_moves_forward() {
    // a real "widget" on PATH, so hiding it (not its absence everywhere) is what fails the check
    let bin = tempfile::tempdir().unwrap();
    let widget = bin.path().join("widget");
    std::fs::write(&widget, "#!/bin/sh\nexit 0\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&widget, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let old_path = std::env::var("PATH").unwrap_or_default();
    unsafe {
        std::env::set_var("PATH", format!("{}:{old_path}", bin.path().display()));
    }

    let d = repo(&[
        ("tests/check.rs", "needs widget on PATH\n"),
        ("install.txt", "pretend CI workflow install step\n"),
    ]);
    let p = d.path();
    let plan = "\
[meta]
check = \"sh -c 'if [ -f tests/check.rs ]; then command -v widget; else true; fi'\"

[meta.check_provides]
widget = \"s2\"

[[slice]]
id = \"s1\"
title = \"s1\"
take = [\"tests/check.rs\"]

[[slice]]
id = \"s2\"
title = \"s2\"
take = [\"install.txt\"]

[fridge]
take = []
";
    Cut::parse(plan).expect("plan parses");
    let report = fix(
        p,
        "main",
        "wip",
        plan,
        None,
        None,
        10,
        &[],
        cake_core::check::DEFAULT_TIMEOUT,
    )
    .expect("fix runs");
    assert!(
        report.fixed,
        "expected every slice to pass after fix; stuck on {:?}, log: {}",
        report.stuck, report.log
    );
    assert_eq!(report.moves.len(), 1, "moves: {:?}", report.moves);
    assert!(report.moves[0].selector.starts_with("tests/check.rs#"));
    assert_eq!(report.moves[0].to, "s2");

    // the fixed plan: tests/check.rs now owned by s2, and both slices pass for real
    let final_report = fix(
        p,
        "main",
        "wip",
        &report.plan,
        None,
        None,
        1,
        &[],
        cake_core::check::DEFAULT_TIMEOUT,
    )
    .unwrap();
    assert!(final_report.fixed);
    assert_eq!(
        final_report.moves.len(),
        0,
        "already fixed: nothing left to move"
    );
}
