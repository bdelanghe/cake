//! `cake fix`: place hunks so every slice's own check passes, on small synthetic repos that stand
//! for the real cases that forced hand `cake move`s on the toolpath plan (2026-11-24): a test
//! that counts files a later slice adds (`classification.rs` -> pr/12-goldens-all-harnesses) and
//! a config file an external tool reads from the slice's own pushed tree (`.gitleaks.toml` ->
//! pr/02-goldens-core). The third case (`qualifier.rs` -> pr/118-ci-hardening, a tool only a
//! later slice's own hunk provides) is in tests/fix_tool_masking.rs.

use std::path::Path;
use std::process::Command;

use cake_core::check::DEFAULT_TIMEOUT;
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

/// Every slice's own check: `None` for one with no check, else cached/ok.
fn checks_by_slice(checks: &[cake_core::fix::SliceCheck]) -> Vec<(String, Option<bool>)> {
    checks.iter().map(|c| (c.slice.clone(), c.ok)).collect()
}

// Case 1 (qualifier.rs -> pr/118-ci-hardening, a tool only a later slice's own hunk provides) is
// covered in tests/fix_tool_masking.rs: it needs a real binary added to `PATH`, which is only
// safe to mutate in a test binary of its own (see that file's module doc).

/// Case 2 (classification.rs -> pr/12-goldens-all-harnesses): a test counts the files under a
/// directory that a LATER slice completes. `classification.rs` names it via
/// `crate_dir().join("snapshots")` — crate-relative, not repo-root-relative — so the test file
/// here lives under `crates/x/tests/` and names `"data"` while the data lives under
/// `crates/x/data/`, the same shape. The failing slice's own hunk (the one naming the directory
/// as a literal) moves forward to whichever other owner holds the rest of it.
#[test]
fn a_test_that_counts_a_crate_relative_directory_a_later_slice_completes_moves_forward() {
    let d = repo(&[
        ("crates/x/tests/reader.rs", "let dir = \"data\";\n"),
        ("crates/x/data/a.txt", "a\n"),
        ("crates/x/data/b.txt", "b\n"),
    ]);
    let p = d.path();
    let plan = "\
[meta]
check = \"sh -c 'if [ -f crates/x/tests/reader.rs ]; then n=$(ls crates/x/data 2>/dev/null | wc -l | tr -d \\\" \\\"); [ \\\"$n\\\" = 2 ]; else true; fi'\"

[[slice]]
id = \"early\"
title = \"early\"
take = [\"crates/x/tests/reader.rs\", \"crates/x/data/a.txt\"]

[[slice]]
id = \"late\"
title = \"late\"
take = [\"crates/x/data/b.txt\"]

[fridge]
take = []
";
    Cut::parse(plan).expect("plan parses");
    let report = fix(p, "main", "wip", plan, None, None, 10, &[], DEFAULT_TIMEOUT).expect("fix runs");
    assert!(
        report.fixed,
        "stuck on {:?}, log: {}",
        report.stuck, report.log
    );
    assert_eq!(report.moves.len(), 1, "moves: {:?}", report.moves);
    assert!(
        report.moves[0]
            .selector
            .starts_with("crates/x/tests/reader.rs#")
    );
    assert_eq!(report.moves[0].to, "late");
}

/// A slice can fail its one check for more than one reason at once (two test files, each
/// reading a directory a later slice completes). Neither hunk moved alone makes the slice pass
/// (the other test file is still missing its files), so `fix` must try them as one batch to the
/// destination they share, not give up after each single candidate fails to verify.
#[test]
fn two_faults_in_one_slice_with_the_same_destination_move_together() {
    let d = repo(&[
        ("crates/x/tests/reader_a.rs", "let dir = \"data_a\";\n"),
        ("crates/x/tests/reader_b.rs", "let dir = \"data_b\";\n"),
        ("crates/x/data_a/1.txt", "a1\n"),
        ("crates/x/data_b/1.txt", "b1\n"),
        ("crates/x/data_a/2.txt", "a2\n"),
        ("crates/x/data_b/2.txt", "b2\n"),
    ]);
    let p = d.path();
    let plan = "\
[meta]
check = \"sh -c 'if [ -f crates/x/tests/reader_a.rs ]; then n=$(ls crates/x/data_a 2>/dev/null | wc -l | tr -d \\\" \\\"); [ \\\"$n\\\" = 2 ] || exit 1; fi; if [ -f crates/x/tests/reader_b.rs ]; then n=$(ls crates/x/data_b 2>/dev/null | wc -l | tr -d \\\" \\\"); [ \\\"$n\\\" = 2 ] || exit 1; fi; exit 0'\"

[[slice]]
id = \"early\"
title = \"early\"
take = [\"crates/x/tests/reader_a.rs\", \"crates/x/tests/reader_b.rs\", \"crates/x/data_a/1.txt\", \"crates/x/data_b/1.txt\"]

[[slice]]
id = \"late\"
title = \"late\"
take = [\"crates/x/data_a/2.txt\", \"crates/x/data_b/2.txt\"]

[fridge]
take = []
";
    Cut::parse(plan).expect("plan parses");
    let report = fix(p, "main", "wip", plan, None, None, 10, &[], DEFAULT_TIMEOUT).expect("fix runs");
    assert!(
        report.fixed,
        "stuck on {:?}, log: {}, tried: {:?}",
        report.stuck, report.log, report.tried
    );
    assert_eq!(report.moves.len(), 2, "moves: {:?}", report.moves);
    let mut selectors: Vec<&str> = report.moves.iter().map(|m| m.selector.as_str()).collect();
    selectors.sort();
    assert!(selectors[0].starts_with("crates/x/tests/reader_a.rs#"));
    assert!(selectors[1].starts_with("crates/x/tests/reader_b.rs#"));
    assert!(report.moves.iter().all(|m| m.to == "late"));
}

/// The same two faults, plus a THIRD `.rs` file that also names `late`'s directory but whose
/// presence or absence the check never looks at (a false lead H1 finds honestly, the same owner
/// as the real fix): the batch that fixes the slice verifies with all three, but minimization
/// must drop the decoy, so the reported moves are only the two that matter.
#[test]
fn a_false_lead_sharing_the_real_fixes_destination_is_dropped_by_minimization() {
    let d = repo(&[
        ("crates/x/tests/reader_a.rs", "let dir = \"data_a\";\n"),
        ("crates/x/tests/reader_b.rs", "let dir = \"data_b\";\n"),
        (
            "crates/x/tests/decoy.rs",
            "let dir = \"crates/x/data_b\";\n",
        ),
        ("crates/x/data_a/1.txt", "a1\n"),
        ("crates/x/data_b/1.txt", "b1\n"),
        ("crates/x/data_a/2.txt", "a2\n"),
        ("crates/x/data_b/2.txt", "b2\n"),
    ]);
    let p = d.path();
    let plan = "\
[meta]
check = \"sh -c 'if [ -f crates/x/tests/reader_a.rs ]; then n=$(ls crates/x/data_a 2>/dev/null | wc -l | tr -d \\\" \\\"); [ \\\"$n\\\" = 2 ] || exit 1; fi; if [ -f crates/x/tests/reader_b.rs ]; then n=$(ls crates/x/data_b 2>/dev/null | wc -l | tr -d \\\" \\\"); [ \\\"$n\\\" = 2 ] || exit 1; fi; exit 0'\"

[[slice]]
id = \"early\"
title = \"early\"
take = [\"crates/x/tests/reader_a.rs\", \"crates/x/tests/reader_b.rs\", \"crates/x/tests/decoy.rs\", \"crates/x/data_a/1.txt\", \"crates/x/data_b/1.txt\"]

[[slice]]
id = \"late\"
title = \"late\"
take = [\"crates/x/data_a/2.txt\", \"crates/x/data_b/2.txt\"]

[fridge]
take = []
";
    Cut::parse(plan).expect("plan parses");
    let report = fix(p, "main", "wip", plan, None, None, 10, &[], DEFAULT_TIMEOUT).expect("fix runs");
    assert!(
        report.fixed,
        "stuck on {:?}, log: {}, tried: {:?}",
        report.stuck, report.log, report.tried
    );
    assert_eq!(
        report.moves.len(),
        2,
        "the decoy should be dropped by minimization: {:?}",
        report.moves
    );
    let mut selectors: Vec<&str> = report.moves.iter().map(|m| m.selector.as_str()).collect();
    selectors.sort();
    assert!(selectors[0].starts_with("crates/x/tests/reader_a.rs#"));
    assert!(selectors[1].starts_with("crates/x/tests/reader_b.rs#"));
    assert!(
        !report
            .moves
            .iter()
            .any(|m| m.selector.starts_with("crates/x/tests/decoy.rs#")),
        "the decoy must not be in the final moves: {:?}",
        report.moves
    );
}

/// Case 3 (.gitleaks.toml -> pr/02-goldens-core): a config file an external tool reads from the
/// slice's OWN pushed tree, declared in `[meta] check_reads`. The failing (earliest) slice lacks
/// it; the fix moves it BACK into that slice, the opposite direction from cases 1 and 2.
#[test]
fn a_config_file_read_from_the_pushed_tree_moves_back_into_the_earliest_failing_slice() {
    let d = repo(&[
        ("secret.txt", "looks-like-a-secret\n"),
        (".fakeleaks.toml", "ALLOW secret.txt\n"),
    ]);
    let p = d.path();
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
    Cut::parse(plan).expect("plan parses");
    let report = fix(p, "main", "wip", plan, None, None, 10, &[], DEFAULT_TIMEOUT).expect("fix runs");
    assert!(
        report.fixed,
        "stuck on {:?}, log: {}",
        report.stuck, report.log
    );
    assert_eq!(report.moves.len(), 1, "moves: {:?}", report.moves);
    assert!(report.moves[0].selector.starts_with(".fakeleaks.toml#"));
    assert_eq!(report.moves[0].to, "core");
}

/// Nothing to fix: every slice's check already passes, so `fix` proposes no moves.
#[test]
fn a_plan_whose_checks_already_pass_gets_no_moves() {
    let d = repo(&[("a.txt", "a\n")]);
    let p = d.path();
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
    let report = fix(p, "main", "wip", plan, None, None, 5, &[], DEFAULT_TIMEOUT).unwrap();
    assert!(report.fixed);
    assert!(report.moves.is_empty());
    assert_eq!(
        checks_by_slice(&report.checks),
        vec![("only".to_string(), Some(true))]
    );
}

/// Never proposes moving a hunk into, or out of, the fridge, even when that would make the
/// numbers add up: the plan author's `[fridge] never` is not something a failing check overrides.
#[test]
fn never_proposes_a_move_into_or_out_of_the_fridge() {
    let d = repo(&[
        ("reader.rs", "let dir = \"data\";\n"),
        ("data/a.txt", "a\n"),
        ("data/b.txt", "b\n"),
    ]);
    let p = d.path();
    // data/b.txt is held in the fridge, not owned by any slice: the count can never reach 2
    // without un-fridging it, which `fix` must never propose on its own.
    let plan = "\
[meta]
check = \"sh -c 'if [ -f reader.rs ]; then n=$(ls data 2>/dev/null | wc -l | tr -d \\\" \\\"); [ \\\"$n\\\" = 2 ]; else true; fi'\"

[[slice]]
id = \"only\"
title = \"only\"
take = [\"reader.rs\", \"data/a.txt\"]

[fridge]
take = [\"data/b.txt\"]
why = \"not ready\"
";
    let report = fix(p, "main", "wip", plan, None, None, 5, &[], DEFAULT_TIMEOUT).unwrap();
    assert!(!report.fixed);
    assert_eq!(report.stuck, Some("only".to_string()));
    assert!(report.moves.is_empty(), "moves: {:?}", report.moves);
}

/// A fault the check finds in EVERY slice alike (a genuinely broken test, not a placement
/// problem) must never be "fixed" by bisecting it one slice forward per round: s2 stands on s1,
/// so moving the hunk changes nothing about why it fails, and `fix` must reject that as no
/// progress rather than report an unverified move.
#[test]
fn a_fault_that_fails_every_slice_alike_is_never_bisected_away() {
    let d = repo(&[
        ("tests/broken.rs", "always fails\n"),
        ("other.txt", "fine\n"),
    ]);
    let p = d.path();
    let plan = "\
[meta]
check = \"sh -c 'if [ -f tests/broken.rs ]; then exit 1; fi; exit 0'\"

[[slice]]
id = \"s1\"
title = \"s1\"
take = [\"tests/broken.rs\"]

[[slice]]
id = \"s2\"
title = \"s2\"
take = [\"other.txt\"]

[fridge]
take = []
";
    let report = fix(p, "main", "wip", plan, None, None, 5, &[], DEFAULT_TIMEOUT).unwrap();
    assert!(!report.fixed, "moves: {:?}", report.moves);
    assert_eq!(report.stuck, Some("s1".to_string()));
    assert!(report.moves.is_empty(), "moves: {:?}", report.moves);
    assert!(
        report
            .tried
            .iter()
            .any(|(m, _)| m.selector.starts_with("tests/broken.rs#") && m.to == "s2"),
        "the bisection candidate should have been tried and rejected: {:?}",
        report.tried
    );
}
