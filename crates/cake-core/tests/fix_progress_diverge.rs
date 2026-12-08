//! `cake fix` where one slice has two independent faults needing TWO DIFFERENT destinations at
//! once. Its own test binary, like tests/fix_tool_masking.rs and tests/fix_progress.rs: it adds a
//! directory to `PATH` for the whole process, which is only safe next to tests that do not touch
//! `PATH` themselves (two `PATH`-mutating tests in one binary can step on each other's tempdir,
//! since `cargo test` runs a binary's tests on separate threads by default).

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

/// A single slice with a tool fault AND a directory fault AT THE SAME TIME, each needing a
/// DIFFERENT destination: neither hunk moved alone, nor the two grouped (they don't share a
/// destination), fixes it — only the union of both candidates does.
#[test]
fn two_faults_in_one_slice_with_different_destinations_move_together() {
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
        ("tests/check_tool.rs", "needs widget on PATH\n"),
        ("tests/reader.rs", "let dir = \"data\";\n"),
        ("data/1.txt", "1\n"),
        ("install.txt", "pretend CI workflow install step\n"),
        ("data/2.txt", "2\n"),
    ]);
    let p = d.path();
    // mix: owns both fault-triggering test files. toolprovider: provides `widget`, stands on
    // mix. dircompleter: completes `data/`, stands on toolprovider.
    let plan = "\
[meta]
check = \"sh -c 'if [ -f tests/check_tool.rs ]; then command -v widget >/dev/null 2>&1 || exit 1; fi; if [ -f tests/reader.rs ]; then n=$(ls data 2>/dev/null | wc -l | tr -d \\\" \\\"); [ \\\"$n\\\" = 2 ] || exit 1; fi; exit 0'\"

[meta.check_provides]
widget = \"toolprovider\"

[[slice]]
id = \"mix\"
title = \"mix\"
take = [\"tests/check_tool.rs\", \"tests/reader.rs\", \"data/1.txt\"]

[[slice]]
id = \"toolprovider\"
title = \"toolprovider\"
take = [\"install.txt\"]

[[slice]]
id = \"dircompleter\"
title = \"dircompleter\"
take = [\"data/2.txt\"]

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
        "stuck on {:?}, log: {}, tried: {:?}",
        report.stuck, report.log, report.tried
    );
    assert_eq!(report.moves.len(), 2, "moves: {:?}", report.moves);
    let to_of = |path_prefix: &str| -> &str {
        report
            .moves
            .iter()
            .find(|m| m.selector.starts_with(path_prefix))
            .map(|m| m.to.as_str())
            .unwrap_or_else(|| panic!("no move for {path_prefix} in {:?}", report.moves))
    };
    assert_eq!(to_of("tests/check_tool.rs#"), "toolprovider");
    assert_eq!(to_of("tests/reader.rs#"), "dircompleter");
}
