//! `cake fix`'s CLI arm, per the 2026-11-24 Fable merge review on cake#80: `--apply` must write
//! nothing unless the run actually got `fixed`, and the process must exit non-zero whenever it
//! did not — "stuck on a slice" and "nothing was checked" alike. The mechanism itself (which move
//! gets proposed, "not iced"/"does not build" rejections, caching) is tested at the library level
//! in `cake-core`'s `tests/fix*.rs`; this file is only about what the binary writes and exits with.

use std::path::Path;
use std::process::Command;

fn git(d: &Path, a: &[&str]) {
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
}

/// main: README; wip: one commit writing every `(path, content)` given, plus `plan.toml`.
fn repo(plan: &str, files: &[(&str, &str)]) -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    git(p, &["init", "-q", "-b", "main"]);
    git(p, &["config", "user.email", "me@x"]);
    git(p, &["config", "user.name", "me"]);
    std::fs::write(p.join("README"), "r\n").unwrap();
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "base"]);
    git(p, &["checkout", "-qb", "wip"]);
    for (f, t) in files {
        let path = p.join(f);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, t).unwrap();
    }
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "wip"]);
    std::fs::write(p.join("plan.toml"), plan).unwrap();
    d
}

fn fix_cmd(d: &Path, extra: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_cake"))
        .current_dir(d)
        .args([
            "fix",
            "--repo",
            ".",
            "--wip",
            "wip",
            "--plan",
            "plan.toml",
            "--no-cache",
        ])
        .args(extra)
        .output()
        .unwrap()
}

/// A check that can never pass (unconditional `false`, no later slice to move anything to): the
/// CLI must exit non-zero AND `--apply` must leave `plan.toml` and `cake.lock` exactly as they
/// were — never a half-applied move for someone to notice and undo by hand.
#[test]
fn apply_writes_nothing_and_exits_nonzero_when_stuck() {
    let plan = "\
[meta]
check = \"false\"

[[slice]]
id = \"only\"
title = \"only\"
take = [\"a.txt\"]

[fridge]
take = []
";
    let d = repo(plan, &[("a.txt", "a\n")]);
    let p = d.path();
    let before = std::fs::read_to_string(p.join("plan.toml")).unwrap();

    let o = fix_cmd(p, &["--apply"]);
    assert!(
        !o.status.success(),
        "a stuck run must exit non-zero: stdout={} stderr={}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(p.join("plan.toml")).unwrap(),
        before,
        "--apply must write nothing when the run is not fixed"
    );
    assert!(
        !p.join("cake.lock").exists(),
        "--apply must not write a lock for an unfixed run"
    );
}

/// A plan with no `[meta] check` and no slice `check` at all: nothing runs, so "every slice's
/// check passes" would be a lie. The CLI must say so and exit non-zero, and `--apply` (even
/// though `report.moves` is empty here anyway) must still write nothing.
#[test]
fn nothing_to_check_exits_nonzero_and_says_so() {
    let plan = "\
[meta]

[[slice]]
id = \"only\"
title = \"only\"
take = [\"a.txt\"]

[fridge]
take = []
";
    let d = repo(plan, &[("a.txt", "a\n")]);
    let p = d.path();

    let o = fix_cmd(p, &[]);
    assert!(!o.status.success());
    let out = format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(
        out.contains("nothing to check"),
        "the message should say nothing was checked: {out}"
    );
    assert!(!p.join("cake.lock").exists());
}

/// `--only` naming a slice the plan does not have is refused before anything runs, and the
/// process exits non-zero naming the bad id.
#[test]
fn an_unknown_only_id_is_refused_and_named() {
    let plan = "\
[meta]
check = \"true\"

[[slice]]
id = \"only\"
title = \"only\"
take = [\"a.txt\"]

[fridge]
take = []
";
    let d = repo(plan, &[("a.txt", "a\n")]);
    let p = d.path();

    let o = fix_cmd(p, &["--only", "nope"]);
    assert!(!o.status.success());
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("nope"),
        "stderr: {}",
        String::from_utf8_lossy(&o.stderr)
    );
}

/// A plan `fix` can actually fix: `--apply` writes the moved plan and a fresh `cake.lock`, and
/// the process exits zero.
#[test]
fn apply_writes_the_fix_and_exits_zero_when_fixed() {
    let plan = "\
[meta]
check = \"sh -c 'if [ -f secret.txt ]; then grep -q ALLOW .fakeleaks.toml; else true; fi'\"
check_reads = [\".fakeleaks.toml\"]

[[slice]]
id = \"core\"
title = \"core\"
take = [\"secret.txt\"]

[[slice]]
id = \"harness\"
title = \"harness\"
take = [\".fakeleaks.toml\"]

[fridge]
take = []
";
    let d = repo(
        plan,
        &[
            ("secret.txt", "looks-like-a-secret\n"),
            (".fakeleaks.toml", "ALLOW secret.txt\n"),
        ],
    );
    let p = d.path();
    let before = std::fs::read_to_string(p.join("plan.toml")).unwrap();

    let o = fix_cmd(p, &["--apply"]);
    assert!(
        o.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    let after = std::fs::read_to_string(p.join("plan.toml")).unwrap();
    assert_ne!(after, before, "the move must be written to plan.toml");
    assert!(after.contains("[[slice]]"));
    assert!(
        p.join("cake.lock").exists(),
        "a fixed and applied run must write cake.lock"
    );
}
