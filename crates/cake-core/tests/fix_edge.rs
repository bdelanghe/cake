//! `cake fix`'s failure paths, per the 2026-11-24 Fable merge review on cake#80: `--only` must
//! never let a move's destination skip its own check (the safety-critical fix), `--max-rounds`
//! running out is reported as stuck (not silently dropped), a move rejected for "not iced" or
//! "does not build" is named in `report.tried`, a by-commit plan has no hunks to try, and a
//! cached PASS is reused while a FAIL never sticks.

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

/// Regression for the Fable review's item 1: with `--only` naming just the slice `fix` is
/// SEARCHING a fix for, a destination's own check must still run — never be skipped because
/// `--only` did not name it. `early`'s only candidate (bisection: it has no declared or textual
/// lead) moves `moved.txt` to `late`, whose own check specifically fails when `moved.txt` is
/// present. Before this fix, `verify_batch` dropped any destination `--only` did not name from
/// the post-move check, so this move would have been accepted and reported as `fixed`.
#[test]
fn only_never_lets_a_moves_destination_skip_its_own_check() {
    let d = repo(&[("moved.txt", "x\n"), ("other.txt", "y\n")]);
    let p = d.path();
    let plan = "\
[meta]
check = \"sh -c 'test ! -f moved.txt'\"

[[slice]]
id = \"early\"
title = \"early\"
take = [\"moved.txt\"]

[[slice]]
id = \"late\"
title = \"late\"
take = [\"other.txt\"]

[fridge]
take = []
";
    Cut::parse(plan).expect("plan parses");
    let only = vec!["early".to_string()];
    let report = fix(p, "main", "wip", plan, None, None, 5, &only, DEFAULT_TIMEOUT).unwrap();
    assert!(
        !report.fixed,
        "moving moved.txt to late only relocates the failure; it must never be reported fixed: {:?}",
        report.moves
    );
    assert_eq!(report.stuck, Some("early".to_string()));
    assert!(report.moves.is_empty(), "moves: {:?}", report.moves);
    assert!(
        report
            .tried
            .iter()
            .any(|(m, why)| m.to == "late" && why.contains("destination late fails its own check")),
        "the move to late must be tried and rejected for its own failing check: {:?}",
        report.tried
    );
}

/// `--only` naming a slice the plan does not have is refused up front, before anything runs:
/// a typo must never silently check zero slices and report "fixed".
#[test]
fn only_names_an_unknown_slice_and_is_refused_before_anything_runs() {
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
    let only = vec!["nope".to_string()];
    let err = fix(p, "main", "wip", plan, None, None, 5, &only, DEFAULT_TIMEOUT).unwrap_err();
    assert!(
        err.to_string().contains("nope"),
        "the error should name the unknown id: {err}"
    );
}

/// A plan where fixing everything takes two independent rounds (an earlier slice's `check_reads`
/// fault, then a later, unrelated one): with `--max-rounds 1`, `fix` applies the first round's
/// move and then stops — it never pretends to be `fixed` just because a budget ran out, and the
/// one move it did make is still reported.
#[test]
fn max_rounds_running_out_reports_stuck_with_the_moves_made_so_far() {
    let d = repo(&[
        ("secretA.txt", "a\n"),
        ("secretB.txt", "b\n"),
        ("cfgA.toml", "ALLOW\n"),
        ("cfgB.toml", "ALLOW\n"),
    ]);
    let p = d.path();
    let plan = "\
[meta]
check = \"sh -c 'if [ -f secretA.txt ]; then grep -q ALLOW cfgA.toml 2>/dev/null || exit 1; fi; if [ -f secretB.txt ]; then grep -q ALLOW cfgB.toml 2>/dev/null || exit 1; fi; exit 0'\"
check_reads = [\"cfgA.toml\", \"cfgB.toml\"]

[[slice]]
id = \"s1\"
title = \"s1\"
take = [\"secretA.txt\"]

[[slice]]
id = \"s2\"
title = \"s2\"
take = [\"secretB.txt\"]

[[slice]]
id = \"s3\"
title = \"s3\"
take = [\"cfgA.toml\", \"cfgB.toml\"]

[fridge]
take = []
";
    Cut::parse(plan).expect("plan parses");
    // sanity: unbounded rounds does fix it (so the max-rounds=1 result below is a budget
    // exhaustion, not a mechanism that never would have worked).
    let full = fix(p, "main", "wip", plan, None, None, 10, &[], DEFAULT_TIMEOUT).unwrap();
    assert!(full.fixed, "stuck on {:?}, log: {}", full.stuck, full.log);
    assert_eq!(full.moves.len(), 2, "moves: {:?}", full.moves);

    let report = fix(p, "main", "wip", plan, None, None, 1, &[], DEFAULT_TIMEOUT).unwrap();
    assert!(
        !report.fixed,
        "one round is not enough for two independent faults: {:?}",
        report.moves
    );
    assert_eq!(report.moves.len(), 1, "moves: {:?}", report.moves);
    assert!(report.moves[0].selector.starts_with("cfgA.toml#"));
    assert_eq!(report.moves[0].to, "s1");
    assert_eq!(report.stuck, Some("s1".to_string()));
}

/// Moving the DEFINITION of a name away from a slice that still USES it breaks `cake deps`'s
/// use-before-definition rule, so `lock::ice` refuses the resulting plan: `verify_batch` must
/// name that candidate "not iced" in `report.tried`, not silently drop it.
#[test]
fn a_move_that_is_not_iced_is_rejected_and_named_in_tried() {
    let d = repo(&[
        ("src/d.rs", "pub fn helper() {}\n"),
        ("src/u.rs", "pub fn user() {\n    helper();\n}\n"),
        ("docs/b.txt", "b\n"),
    ]);
    let p = d.path();
    let plan = "\
[meta]
check = \"false\"

[[slice]]
id = \"A\"
title = \"A\"
take = [\"src/d.rs\", \"src/u.rs\"]

[[slice]]
id = \"B\"
title = \"B\"
check = \"true\"
take = [\"docs/b.txt\"]

[fridge]
take = []
";
    Cut::parse(plan).expect("plan parses");
    let report = fix(p, "main", "wip", plan, None, None, 3, &[], DEFAULT_TIMEOUT).unwrap();
    // A's check is unconditionally "false": no move can ever fix it, which is the point — this
    // test is about what lands in `tried`, not about reaching `fixed`.
    assert!(!report.fixed);
    assert_eq!(report.stuck, Some("A".to_string()));
    assert!(
        report
            .tried
            .iter()
            .any(|(m, why)| m.selector.starts_with("src/d.rs#") && why == "not iced"),
        "moving the definition away while the use stays behind must be rejected as not iced: {:?}",
        report.tried
    );
}

/// main: README; wip: a two-crate cargo workspace (`a` depends on `b` by path) plus a lockfile.
fn cargo_workspace() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    out(p, &["init", "-q", "-b", "main"]);
    out(p, &["config", "user.email", "me@x"]);
    out(p, &["config", "user.name", "me"]);
    std::fs::write(p.join("README"), "r\n").unwrap();
    out(p, &["add", "-A"]);
    out(p, &["commit", "-qm", "base"]);
    out(p, &["checkout", "-qb", "wip"]);
    std::fs::write(
        p.join("Cargo.toml"),
        "[workspace]\nmembers = [\n    \"crates/a\",\n    \"crates/b\",\n]\nresolver = \"2\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(p.join("crates/a/src")).unwrap();
    std::fs::create_dir_all(p.join("crates/b/src")).unwrap();
    std::fs::write(
        p.join("crates/a/Cargo.toml"),
        "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\nb = { path = \"../b\" }\n",
    )
    .unwrap();
    std::fs::write(p.join("crates/a/src/lib.rs"), "").unwrap();
    std::fs::write(
        p.join("crates/b/Cargo.toml"),
        "[package]\nname = \"b\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    std::fs::write(p.join("crates/b/src/lib.rs"), "").unwrap();
    std::fs::create_dir_all(p.join("docs")).unwrap();
    std::fs::write(p.join("docs/b.txt"), "b\n").unwrap();
    let o = Command::new("cargo")
        .args(["generate-lockfile", "--offline"])
        .current_dir(p)
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    out(p, &["add", "-A"]);
    out(p, &["commit", "-qm", "wip: the workspace"]);
    d
}

/// A slice that owns both crates lets a bisection candidate move one crate's manifest away while
/// the dependent crate's manifest (with its path dependency) stays behind: the slice no longer
/// builds, and `verify_batch` must name that candidate "does not build" in `report.tried`.
#[test]
fn a_move_that_does_not_build_is_rejected_and_named_in_tried() {
    let d = cargo_workspace();
    let p = d.path();
    let plan = "\
[meta]
check = \"false\"

[[slice]]
id = \"A\"
title = \"A\"
take = [\"Cargo.toml\", \"Cargo.lock\", \"crates/a/**\", \"crates/b/**\"]

[[slice]]
id = \"B\"
title = \"B\"
check = \"true\"
take = [\"docs/b.txt\"]

[fridge]
take = []
";
    Cut::parse(plan).expect("plan parses");
    let report = fix(p, "main", "wip", plan, None, None, 3, &[], DEFAULT_TIMEOUT).unwrap();
    assert!(!report.fixed);
    assert_eq!(report.stuck, Some("A".to_string()));
    assert!(
        report.tried.iter().any(|(_, why)| why == "does not build"),
        "moving a workspace member's manifest away from its dependent must be rejected as not \
         building: {:?}",
        report.tried
    );
}

/// A plan whose slices are whole commits ([`Cut::by_commit`]) has no hunks to move: `fix` only
/// runs its checks, and a failure there is reported stuck with no candidate even attempted.
#[test]
fn a_by_commit_plan_with_a_failing_check_is_stuck_with_no_moves_attempted() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    out(p, &["init", "-q", "-b", "main"]);
    out(p, &["config", "user.email", "me@x"]);
    out(p, &["config", "user.name", "me"]);
    std::fs::write(p.join("f"), "a\n").unwrap();
    out(p, &["add", "-A"]);
    out(p, &["commit", "-qm", "base"]);
    out(p, &["checkout", "-qb", "wip"]);
    std::fs::write(p.join("f"), "a\nb\n").unwrap();
    out(p, &["commit", "-qam", "step"]);
    let commit = out(p, &["rev-parse", "HEAD"]);
    let plan = format!(
        "[meta]\nbase = 'main'\ncheck = 'false'\n[[slice]]\nid = 'one'\ntitle = 'one'\ncommit = '{commit}'\n[fridge]\ntake = []\n"
    );
    let cut = Cut::parse(&plan).unwrap();
    assert!(cut.by_commit());
    let report = fix(p, "main", "wip", &plan, None, None, 3, &[], DEFAULT_TIMEOUT).unwrap();
    assert!(!report.fixed);
    assert_eq!(report.stuck, Some("one".to_string()));
    assert!(report.moves.is_empty());
    assert!(report.tried.is_empty());
}

/// A passing slice's check is cached and reused on the next `fix` run against the same
/// `cache_dir`; a failing one never is, so it reruns every time (see `check`'s module doc for
/// why a FAIL must never stick around).
#[test]
fn a_passing_checks_cache_is_reused_a_failing_ones_never_is() {
    let d = repo(&[("a.txt", "a\n"), ("b.txt", "b\n")]);
    let p = d.path();
    let plan = "\
[meta]

[[slice]]
id = \"ok\"
title = \"ok\"
check = \"true\"
take = [\"a.txt\"]

[[slice]]
id = \"bad\"
title = \"bad\"
check = \"false\"
take = [\"b.txt\"]

[fridge]
take = []
";
    let cache = tempfile::tempdir().unwrap();
    let first = fix(
        p,
        "main",
        "wip",
        plan,
        None,
        Some(cache.path()),
        3,
        &[],
        DEFAULT_TIMEOUT,
    )
    .unwrap();
    assert!(!first.fixed);
    assert_eq!(first.stuck, Some("bad".to_string()));
    let ok1 = first.checks.iter().find(|c| c.slice == "ok").unwrap();
    let bad1 = first.checks.iter().find(|c| c.slice == "bad").unwrap();
    assert_eq!(ok1.ok, Some(true));
    assert!(!ok1.cached, "nothing to reuse on the first run");
    assert_eq!(bad1.ok, Some(false));
    assert!(!bad1.cached);

    let second = fix(
        p,
        "main",
        "wip",
        plan,
        None,
        Some(cache.path()),
        3,
        &[],
        DEFAULT_TIMEOUT,
    )
    .unwrap();
    let ok2 = second.checks.iter().find(|c| c.slice == "ok").unwrap();
    let bad2 = second.checks.iter().find(|c| c.slice == "bad").unwrap();
    assert!(ok2.cached, "a pass must be reused from the cache");
    assert!(
        !bad2.cached,
        "a fail must never be cached: it has to run again every time"
    );
}
