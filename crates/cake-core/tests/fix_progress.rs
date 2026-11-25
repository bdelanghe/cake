//! `cake fix` on a plan with TWO independent faults (the shape of the real toolpath dry run,
//! which has a `check_reads` fault on pr/02 and a `check_provides` fault on a later slice at the
//! same time): each round fixes the earliest remaining failure and makes progress past it,
//! rather than only accepting a move that makes every slice pass in one step.
//!
//! Its own test binary, like tests/fix_tool_masking.rs, because it adds a directory to `PATH` for
//! the whole process.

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

#[test]
fn two_independent_faults_are_fixed_one_round_at_a_time_in_plan_order() {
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
        ("secret.txt", "looks-like-a-secret\n"),
        ("tests/check.rs", "needs widget on PATH\n"),
        ("install.txt", "pretend CI workflow install step\n"),
        (".fakeleaks.toml", "ALLOW secret.txt\n"),
    ]);
    let p = d.path();
    // core: owns secret.txt only -> fails check_reads (.fakeleaks.toml is "late"'s).
    // mid (stands on core): owns tests/check.rs, needs `widget`, which only "late" provides.
    // late (stands on mid): owns install.txt and .fakeleaks.toml.
    let plan = "\
[meta]
check = \"sh -c 'if [ -f secret.txt ]; then grep -q ALLOW .fakeleaks.toml 2>/dev/null || exit 1; fi; if [ -f tests/check.rs ]; then command -v widget >/dev/null 2>&1 || exit 1; fi; exit 0'\"
check_reads = [\".fakeleaks.toml\"]

[meta.check_provides]
widget = \"late\"

[[slice]]
id = \"core\"
title = \"core\"
take = [\"secret.txt\"]

[[slice]]
id = \"mid\"
title = \"mid\"
take = [\"tests/check.rs\"]

[[slice]]
id = \"late\"
title = \"late\"
take = [\"install.txt\", \".fakeleaks.toml\"]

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
        "stuck on {:?}, log: {}",
        report.stuck, report.log
    );
    assert_eq!(report.moves.len(), 2, "moves: {:?}", report.moves);
    assert!(
        report.moves[0].selector.starts_with(".fakeleaks.toml#"),
        "first move fixes core's check_reads fault: {:?}",
        report.moves[0]
    );
    assert_eq!(report.moves[0].to, "core");
    assert!(
        report.moves[1].selector.starts_with("tests/check.rs#"),
        "second move fixes mid's check_provides fault: {:?}",
        report.moves[1]
    );
    assert_eq!(report.moves[1].to, "late");
}

// A single slice with two faults needing two DIFFERENT destinations is covered in
// tests/fix_progress_diverge.rs: a second test here that also mutates `PATH` would race it.
