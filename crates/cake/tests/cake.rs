use std::path::Path;
use std::process::Command;

use cake_core::cut::Cut;
use cake_core::diff::{hunk_id, parse};
use cake_core::resolve::{Problem, glob, resolve};
use cake_core::tree::{tree_check, units};

/// `$XDG_STATE_HOME` for every cake run here, never the host's: a served slice, a stand and a
/// landing ask for fresh shop snapshots beside the ones in `$XDG_STATE_HOME/cake-serve/ui`, and
/// none live here.
const NO_STATE: &str = concat!(env!("CARGO_TARGET_TMPDIR"), "/xdg-state");

/// The cake binary, with [`NO_STATE`] as its state folder.
/// the requests serve pr makes, but for the `cake` label every PR it serves carries (each checked here)
fn but_labels(v: &serde_json::Value) -> Vec<serde_json::Value> {
    let (labels, rest): (Vec<_>, Vec<_>) = v["requests"]
        .as_array()
        .unwrap()
        .iter()
        .cloned()
        .partition(|r| r["path"].as_str().unwrap().ends_with("/labels"));
    for l in &labels {
        assert_eq!(l["method"], "PUT", "{l}");
        assert!(
            l["body"]["labels"]
                .as_array()
                .unwrap()
                .contains(&serde_json::json!("cake")),
            "{l}"
        );
    }
    rest
}

fn cake_bin() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_cake"));
    c.env("XDG_STATE_HOME", NO_STATE);
    c
}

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

/// base: a.txt (10 lines), shared.txt (two far-apart lines); wip changes both files.
fn repo() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    git(p, &["init", "-q", "-b", "main"]);
    git(p, &["config", "user.email", "t@t"]);
    git(p, &["config", "user.name", "t"]);
    let a: String = (1..=10).map(|i| format!("a{i}\n")).collect();
    let s: String = (1..=20).map(|i| format!("s{i}\n")).collect();
    std::fs::write(p.join("a.txt"), a).unwrap();
    std::fs::write(p.join("shared.txt"), s).unwrap();
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "base"]);
    git(p, &["branch", "wip"]);
    git(p, &["checkout", "-q", "wip"]);
    let a: String = (1..=10)
        .map(|i| {
            if i == 5 {
                "A5\n".into()
            } else {
                format!("a{i}\n")
            }
        })
        .collect();
    let s: String = (1..=20)
        .map(|i| match i {
            2 => "S2\n".into(),
            18 => "S18\n".into(),
            _ => format!("s{i}\n"),
        })
        .collect();
    std::fs::write(p.join("a.txt"), a).unwrap();
    std::fs::write(p.join("shared.txt"), s).unwrap();
    std::fs::write(p.join("new.txt"), "n\n").unwrap();
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "wip"]);
    d
}

/// One qualifier intent record a line, on `file`, for `.qual`.
fn intent(id: &str, file: &str, summary: &str) -> String {
    format!(
        r#"{{"metabox":"1","type":"annotation","subject":"{file}","issuer":"seat:t","created_at":"2026-12-02T00:00:00Z","id":"{id}","body":{{"kind":"intent","summary":"{summary}"}}}}"#
    )
}

/// [`repo`], with an intent record on every changed file in the wip's `.qual` (which a plan keeps
/// out with `never = ['.qual']`), so every slice's PR fields render and `serve pr` sends them.
fn intended() -> tempfile::TempDir {
    let d = repo();
    let p = d.path();
    let q = [
        intent("i1", "a.txt", "A changes"),
        intent("i2", "shared.txt", "Shared changes"),
        intent("i3", "new.txt", "New file"),
    ]
    .join("\n");
    std::fs::write(p.join(".qual"), q + "\n").unwrap();
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "intents"]);
    d
}

#[test]
fn hunk_id_ignores_context_and_position() {
    assert_eq!(hunk_id(&["-a", "+b"]), hunk_id(&["-a", "+b"]));
    assert_ne!(hunk_id(&["-a", "+b"]), hunk_id(&["-a", "+c"]));
    assert_eq!(hunk_id(&["-a", "+b"]).len(), 12);
}

#[test]
fn a_diff_is_split_into_hunks_with_ids() {
    let d = repo();
    let us = units(d.path(), "main", "wip").unwrap();
    let shared: Vec<_> = us.iter().filter(|u| u.path == "shared.txt").collect();
    assert_eq!(shared.len(), 2, "two far-apart changes are two hunks");
    assert_ne!(shared[0].id, shared[1].id);
    assert_eq!(us.len(), 4);
    assert!(parse("").is_empty());
}

/// The units (paths, ids, hunks, order) are the same whatever the user's diff config says: a
/// laptop with diff.noprefix or diff.orderFile and CI cut the same cake.
#[test]
fn units_do_not_depend_on_the_users_diff_config() {
    let d = repo();
    let p = d.path();
    // a rename too, so rename detection shows
    git(p, &["mv", "a.txt", "moved.txt"]);
    git(p, &["commit", "-qm", "rename"]);
    let key = |us: Vec<cake_core::diff::Unit>| -> Vec<(String, String, String, bool)> {
        us.into_iter()
            .map(|u| (u.path, u.id, u.body, u.whole_file))
            .collect()
    };
    let plain = key(units(p, "main", "wip").unwrap());
    assert!(plain.iter().all(|(path, ..)| !path.is_empty()), "{plain:?}");
    std::fs::write(p.join(".order"), "shared.txt\nnew.txt\n").unwrap();
    for (k, v) in [
        ("diff.noprefix", "true"),
        ("diff.mnemonicPrefix", "true"),
        ("diff.algorithm", "patience"),
        ("diff.renames", "false"),
        ("diff.orderFile", ".order"),
        ("diff.indentHeuristic", "false"),
        ("diff.interHunkContext", "10"),
        ("diff.relative", "true"),
    ] {
        git(p, &["config", k, v]);
    }
    assert_eq!(key(units(p, "main", "wip").unwrap()), plain);
}

#[test]
fn globs() {
    assert!(glob("crates/*/src/lib.rs", "crates/x/src/lib.rs"));
    assert!(!glob("crates/*/lib.rs", "crates/x/src/lib.rs"));
    assert!(glob("pr/**", "pr/patches/1.patch"));
}

fn cut(text: &str) -> Cut {
    Cut::parse(text).unwrap()
}

#[test]
fn every_unit_in_exactly_one_owner_and_a_hunk_selector_splits_a_shared_file() {
    let d = repo();
    let us = units(d.path(), "main", "wip").unwrap();
    let first = us
        .iter()
        .find(|u| u.path == "shared.txt")
        .unwrap()
        .id
        .clone();
    let c = cut(&format!(
        r#"
[[slice]]
id = "pr/1"
take = ["a.txt", "shared.txt#{first}"]
[[slice]]
id = "pr/2"
take = ["shared.txt", "new.txt"]
[hold]
take = []
"#
    ));
    let owned = resolve(&us, &c).unwrap();
    assert_eq!(owned["pr/1"].len(), 2);
    assert_eq!(
        owned["pr/2"].len(),
        2,
        "the other shared hunk (path) and new.txt"
    );
    tree_check(d.path(), "main", "wip", &c).unwrap();
}

#[test]
fn an_unclaimed_unit_is_unassigned_and_fails() {
    let d = repo();
    let us = units(d.path(), "main", "wip").unwrap();
    let c = cut("[[slice]]\nid='pr/1'\ntake=['a.txt']\n[hold]\ntake=['new.txt']\n");
    let p = resolve(&us, &c).unwrap_err();
    assert_eq!(
        p.iter()
            .filter(|x| matches!(x, Problem::Unassigned { .. }))
            .count(),
        2
    );
}

#[test]
fn equal_strength_claims_are_contested_not_tie_broken() {
    let d = repo();
    let us = units(d.path(), "main", "wip").unwrap();
    let c = cut(
        "[[slice]]\nid='pr/1'\ntake=['a.txt','shared.txt','new.txt']\n[[slice]]\nid='pr/2'\ntake=['a.txt']\n[hold]\ntake=[]\n",
    );
    let p = resolve(&us, &c).unwrap_err();
    assert!(
        p.iter()
            .any(|x| matches!(x, Problem::Contested { path, .. } if path == "a.txt"))
    );
}

#[test]
fn a_vanished_hunk_selector_and_a_bad_base_are_named() {
    let d = repo();
    let us = units(d.path(), "main", "wip").unwrap();
    let c = cut(
        "[[slice]]\nid='pr/1'\nbase='pr/9'\ntake=['a.txt','shared.txt','new.txt','a.txt#deadbeef0000']\n[hold]\ntake=[]\n",
    );
    let p = resolve(&us, &c).unwrap_err();
    assert!(p.iter().any(|x| matches!(x, Problem::BadBase { .. })));
    assert!(p.iter().any(|x| matches!(x, Problem::VanishedHunk { .. })));
}

#[test]
fn a_glob_loses_to_an_exact_path() {
    let d = repo();
    let us = units(d.path(), "main", "wip").unwrap();
    let c = cut(
        "[[slice]]\nid='pr/1'\ntake=['*.txt']\n[[slice]]\nid='pr/2'\ntake=['new.txt']\n[hold]\ntake=[]\n",
    );
    let owned = resolve(&us, &c).unwrap();
    assert_eq!(owned["pr/2"].len(), 1);
    assert_eq!(owned["pr/1"].len(), 3);
    tree_check(d.path(), "main", "wip", &c).unwrap();
}

#[test]
fn slice_writes_a_patch_and_tree_per_slice_and_the_stack_ends_at_wips_tree() {
    use cake_core::tree::slice;
    let d = repo();
    let c = cut(
        "[[slice]]\nid='pr/1'\ntake=['a.txt']\n[[slice]]\nid='pr/2'\ntake=['shared.txt']\n[box]\ntake=['new.txt']\nwhy='held'\n",
    );
    let out = tempfile::tempdir().unwrap();
    let made = slice(d.path(), "main", "wip", &c, out.path()).unwrap();
    assert_eq!(made.len(), 3, "two slices and the fridge");
    let p1 = std::fs::read_to_string(out.path().join("pr_1/patch")).unwrap();
    assert!(p1.contains("a.txt") && !p1.contains("shared.txt"));
    assert!(
        std::fs::read_to_string(out.path().join("pr_2/patch"))
            .unwrap()
            .contains("shared.txt")
    );
    let want = Command::new("git")
        .arg("-C")
        .arg(d.path())
        .args(["rev-parse", "wip^{tree}"])
        .output()
        .unwrap();
    assert_eq!(
        made.last().unwrap().1,
        String::from_utf8_lossy(&want.stdout).trim()
    );
}

#[test]
fn crlf_lines_survive_the_cut() {
    let d = repo();
    let p = d.path();
    std::fs::write(p.join("crlf.txt"), "one\r\ntwo\r\n").unwrap();
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "crlf"]);
    let c = cut(
        "[[slice]]\nid='pr/1'\ntake=['crlf.txt']\n[box]\ntake=['a.txt','shared.txt','new.txt']\n",
    );
    tree_check(p, "main", "wip", &c).unwrap();
}

#[test]
fn jj_lib_ices_files_by_fileset_on_tree_ids() {
    use jj_verbs::{FileProblem, Jj};
    let d = repo();
    let sha = |r: &str| {
        let o = Command::new("git")
            .arg("-C")
            .arg(d.path())
            .args(["rev-parse", r])
            .output()
            .unwrap();
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    };
    let (base, wip) = (sha("main"), sha("wip"));
    let jj = Jj::open(d.path()).unwrap();
    let ok = jj
        .ice_files(
            &base,
            &wip,
            &[
                ("pr/1".into(), "a.txt | new.txt".into()),
                ("fridge".into(), "shared.txt".into()),
            ],
        )
        .unwrap()
        .unwrap();
    assert_eq!(ok.len(), 2);
    assert_eq!(ok.last().unwrap().1, {
        let o = Command::new("git")
            .arg("-C")
            .arg(d.path())
            .args(["rev-parse", "wip^{tree}"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    });
    let bad = jj
        .ice_files(
            &base,
            &wip,
            &[
                ("pr/1".into(), "a.txt".into()),
                ("pr/2".into(), "a.txt | shared.txt".into()),
            ],
        )
        .unwrap()
        .unwrap_err();
    assert!(bad.contains(&FileProblem::Crumb("new.txt".into())));
    assert!(
        bad.iter()
            .any(|p| matches!(p, FileProblem::Contested(n, _) if n == "a.txt"))
    );
    // a ref name resolves too
    assert!(
        jj.ice_files("main", "wip", &[("all".into(), "all()".into())])
            .unwrap()
            .is_ok()
    );
}

const PLAN: &str = "[[slice]]\nid='pr/1'\ntake=['a.txt','shared.txt']\n[fridge]\ntake=['new.txt']\nwhy='held'\n";

#[test]
fn the_fridge_table_is_named_fridge_and_the_old_box_and_hold_names_still_parse() {
    for name in ["fridge", "box", "hold"] {
        let c = cut(&format!(
            "[[slice]]\nid='a'\ntake=['x']\n[{name}]\ntake=['y']\n"
        ));
        assert_eq!(c.fridge.take, ["y"], "[{name}]");
    }
}

#[test]
fn ice_computes_a_lock_that_pins_plan_commits_and_every_step_tree() {
    use cake_core::lock::ice;
    let d = repo();
    let lock = ice(d.path(), "main", "wip", PLAN, &cut(PLAN)).unwrap();
    assert_eq!(lock.steps.len(), 2, "pr/1 then the fridge");
    assert_eq!(lock.steps[0].owner, "pr/1");
    assert_eq!(lock.steps[1].owner, "fridge");
    assert_eq!(lock.base.len(), 40, "refs are pinned to commit ids");
    assert_eq!(lock.wip.len(), 40);
    assert_eq!(lock.plan_sha256.len(), 64);
    assert_eq!(
        lock.steps.last().unwrap().tree,
        lock.final_tree,
        "the last step is wip's tree"
    );
    // round trip through the file format
    let again = cake_core::lock::Lock::parse(&lock.to_toml()).unwrap();
    assert_eq!(again, lock);
}

#[test]
fn a_cake_with_an_unclaimed_hunk_is_not_iced_and_names_the_crumbs() {
    use cake_core::lock::ice;
    let d = repo();
    let p = "[[slice]]\nid='pr/1'\ntake=['a.txt']\n[box]\ntake=['new.txt']\n";
    let why = ice(d.path(), "main", "wip", p, &cut(p)).unwrap_err();
    assert!(!why.is_empty());
    assert!(why.iter().any(|w| w.contains("shared.txt")), "{why:?}");
}

#[test]
fn a_stale_lock_is_not_iced_with_the_reason() {
    use cake_core::lock::{ice, stale};
    let d = repo();
    let lock = ice(d.path(), "main", "wip", PLAN, &cut(PLAN)).unwrap();
    assert!(stale(&lock, &lock).is_empty());
    // the plan changed
    let p2 = format!("{PLAN}# edited\n");
    let l2 = ice(d.path(), "main", "wip", &p2, &cut(&p2)).unwrap();
    let why = stale(&lock, &l2);
    assert!(why.iter().any(|w| w.contains("plan")), "{why:?}");
    // wip moved
    git(d.path(), &["commit", "-q", "--allow-empty", "-m", "more"]);
    let l3 = ice(d.path(), "main", "wip", PLAN, &cut(PLAN)).unwrap();
    let why = stale(&lock, &l3);
    assert!(why.iter().any(|w| w.contains("wip")), "{why:?}");
}

#[test]
fn ice_check_is_read_only_and_fails_without_a_matching_lock() {
    let d = repo();
    std::fs::write(d.path().join("plan.toml"), PLAN).unwrap();
    let run = |extra: &[&str]| {
        cake_bin()
            .current_dir(d.path())
            .args(["ice", "--repo", ".", "--wip", "wip", "--plan", "plan.toml"])
            .args(extra)
            .output()
            .unwrap()
    };
    let o = run(&["--check"]);
    assert!(!o.status.success(), "no lock yet: not iced");
    assert!(String::from_utf8_lossy(&o.stderr).contains("not iced"));
    assert!(
        !d.path().join("cake.lock").exists(),
        "--check writes nothing"
    );
    assert!(run(&[]).status.success());
    assert!(d.path().join("cake.lock").exists());
    assert!(run(&["--check"]).status.success(), "lock matches");
}

/// A wip keeps its lock in its tree under `[fridge] never = ['cake/live/**']`: `cake ice` on the
/// wip, then the lock committed on top. The plan sits untracked beside the tree.
const LIVE_PLAN: &str = "[[slice]]\nid='pr/1'\ntake=['a.txt','shared.txt']\n[fridge]\ntake=['new.txt']\nwhy='held'\nnever=['cake/live/**']\n";

fn iced_with_lock_on_top() -> tempfile::TempDir {
    let d = repo();
    let p = d.path();
    std::fs::write(p.join("plan.toml"), LIVE_PLAN).unwrap();
    std::fs::create_dir_all(p.join("cake/live")).unwrap();
    let o = ice_live(p, &[]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    git(p, &["add", "cake/live/cake.lock"]);
    git(p, &["commit", "-qm", "lock"]);
    d
}

fn ice_live(p: &Path, extra: &[&str]) -> std::process::Output {
    cake_bin()
        .current_dir(p)
        .args([
            "ice",
            "--repo",
            ".",
            "--plan",
            "plan.toml",
            "--lock",
            "cake/live/cake.lock",
            "--base",
            "main",
        ])
        .args(extra)
        .output()
        .unwrap()
}

#[test]
fn ice_check_passes_a_wip_that_is_the_locks_wip_plus_a_lock_commit() {
    let d = iced_with_lock_on_top();
    let p = d.path();
    let recorded = String::from_utf8(
        Command::new("git")
            .arg("-C")
            .arg(p)
            .args(["rev-parse", "HEAD~1"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let recorded = recorded.trim();
    let before = std::fs::read_to_string(p.join("cake/live/cake.lock")).unwrap();
    let o = ice_live(p, &["--check", "--wip", "HEAD"]);
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(
        o.status.success(),
        "{out}{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(
        out.contains(&format!(
            "lock iced on {recorded}; later commits touch only never paths"
        )),
        "{out}"
    );
    assert_eq!(
        std::fs::read_to_string(p.join("cake/live/cake.lock")).unwrap(),
        before,
        "--check writes nothing"
    );
    assert!(
        ice_live(p, &["--check", "--wip", "HEAD~1"])
            .status
            .success()
    );
}

#[test]
fn ice_check_fails_when_a_later_commit_touches_a_served_path() {
    let d = iced_with_lock_on_top();
    let p = d.path();
    std::fs::write(p.join("a.txt"), "changed\n").unwrap();
    git(p, &["commit", "-qam", "touches a served path"]);
    let o = ice_live(p, &["--check", "--wip", "HEAD"]);
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("stale or missing"));
}

#[test]
fn ice_check_fails_when_the_lock_was_iced_on_a_non_ancestor() {
    let d = iced_with_lock_on_top();
    let p = d.path();
    // the same lock file, committed on a line of history that does not contain the recorded wip
    git(p, &["checkout", "-q", "-b", "other", "main"]);
    git(p, &["checkout", "-q", "wip", "--", "cake/live/cake.lock"]);
    git(p, &["commit", "-qm", "lock on another line"]);
    let o = ice_live(p, &["--check", "--wip", "HEAD"]);
    assert!(!o.status.success());
    assert!(!String::from_utf8_lossy(&o.stdout).contains("lock iced on"));
}

fn cake_json(d: &Path, verb: &[&str]) -> (bool, serde_json::Value) {
    let o = cake_bin()
        .current_dir(d)
        .args(verb)
        .args([
            "--repo",
            ".",
            "--wip",
            "wip",
            "--plan",
            "plan.toml",
            "--json",
        ])
        .output()
        .unwrap();
    let v = serde_json::from_slice(&o.stdout).unwrap_or_else(|e| {
        panic!(
            "{verb:?}: stdout is not JSON ({e}): {}",
            String::from_utf8_lossy(&o.stdout)
        )
    });
    (o.status.success(), v)
}

#[test]
fn every_verb_speaks_json_with_the_same_structs() {
    let d = repo();
    std::fs::write(d.path().join("plan.toml"), PLAN).unwrap();
    let p = d.path();

    let (ok, v) = cake_json(p, &["ice"]);
    assert!(ok);
    assert_eq!(v["iced"], true);
    assert_eq!(v["steps"][0]["owner"], "pr/1");
    assert_eq!(v["steps"][1]["owner"], "fridge");
    assert_eq!(v["written"], true);

    let (ok, v) = cake_json(p, &["ice", "--check"]);
    assert!(ok);
    assert_eq!(v["written"], false, "--check is read-only");

    let (ok, v) = cake_json(p, &["crumbs"]);
    assert!(ok);
    assert_eq!(v["crumbs"], serde_json::json!([]));

    let (ok, v) = cake_json(p, &["fridge"]);
    assert!(ok);
    assert_eq!(v["why"], "held");
    assert_eq!(v["take"][0], "new.txt");

    let (ok, v) = cake_json(p, &["list"]);
    assert!(ok);
    assert!(
        v.as_array()
            .unwrap()
            .iter()
            .any(|h| h["path"] == "new.txt" && h["id"].is_string())
    );

    let (ok, v) = cake_json(p, &["slice", "--out", "out"]);
    assert!(ok);
    assert_eq!(v[0]["owner"], "pr/1");
    assert_eq!(v[1]["owner"], "fridge");
}

#[test]
fn a_cake_that_is_not_iced_says_so_in_json_and_exits_nonzero() {
    let d = repo();
    let p = "[[slice]]\nid='pr/1'\ntake=['a.txt']\n[fridge]\ntake=['new.txt']\n";
    std::fs::write(d.path().join("plan.toml"), p).unwrap();
    let (ok, v) = cake_json(d.path(), &["ice"]);
    assert!(!ok);
    assert_eq!(v["iced"], false);
    assert!(
        v["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r.as_str().unwrap().contains("shared.txt"))
    );
    assert!(!d.path().join("cake.lock").exists());
    let (ok, v) = cake_json(d.path(), &["crumbs"]);
    assert!(!ok, "crumbs exist");
    assert!(!v["crumbs"].as_array().unwrap().is_empty());
}

/// GitHub ignores `merge=union`, so two slices on the trunk that both add a record to one `.qual`
/// cannot both land as they are. `ice` names the pair and the file and still ices. Slices that
/// stand on each other are not compared, and what two slices share below them is no conflict.
#[test]
fn ice_names_two_slices_that_conflict_on_github() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    git(p, &["init", "-q", "-b", "main"]);
    git(p, &["config", "user.email", "me@x"]);
    git(p, &["config", "user.name", "me"]);
    git(p, &["config", "commit.gpgsign", "false"]);
    std::fs::write(p.join(".gitattributes"), "*.qual merge=union\n").unwrap();
    std::fs::write(p.join(".qual"), "{\"n\":1}\n").unwrap();
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "base"]);
    git(p, &["checkout", "-qb", "wip"]);
    std::fs::write(p.join(".qual"), "{\"n\":1}\n{\"n\":2}\n{\"n\":3}\n{\"n\":4}\n").unwrap();
    std::fs::write(p.join("c.txt"), "c\n").unwrap();
    git(p, &["commit", "-qam", "wip"]);
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "wip c"]);
    let ice = |b: &str, c: &str| {
        let slice = |id: &str, base: &str, take: &str| {
            format!("[[slice]]\nid='{id}'\nbase='{base}'\ntake=['{take}']\n")
        };
        let plan = format!(
            "{}{}{}[fridge]\ntake=['.qual:+4']\n",
            slice("a", "main", ".qual:+2"),
            slice("b", b, ".qual:+3"),
            slice("c", c, "c.txt")
        );
        std::fs::write(p.join("plan.toml"), plan).unwrap();
        let (ok, v) = cake_json(p, &["ice"]);
        assert!(ok && v["iced"] == true, "{v}");
        let o = cake_bin()
            .current_dir(p)
            .args(["ice", "--check", "--repo", ".", "--wip", "wip", "--plan", "plan.toml"])
            .output()
            .unwrap();
        assert!(o.status.success(), "a warning, never a refusal");
        (v["github_conflicts"].clone(), String::from_utf8(o.stderr).unwrap())
    };
    // each on the trunk
    let (v, err) = ice("main", "main");
    assert_eq!(v, serde_json::json!([{"slices": ["a", "b"], "files": [".qual"]}]));
    assert!(err.contains("warning: slices a and b") && err.contains("conflict in .qual."), "{err}");
    // b on a, and c on a beside it: nothing to say
    for c in ["b", "a", "main"] {
        let (v, err) = ice("a", c);
        assert!(v.is_null(), "c on {c}: {v}");
        assert!(!err.contains("warning"), "c on {c}: {err}");
    }
    // c on b touches another file: the conflict is b's, named once
    let (v, err) = ice("main", "b");
    assert_eq!(v, serde_json::json!([{"slices": ["a", "b"], "files": [".qual"]}]));
    assert_eq!(err.matches("do not stand on each other").count(), 1, "{err}");
    // a check that cannot run says so, and is not a clean one
    std::fs::create_dir_all(p.join(".git/info")).unwrap();
    std::fs::write(p.join(".git/info/attributes"), "*.x merge=union\n").unwrap();
    let (ok, v) = cake_json(p, &["ice"]);
    assert!(ok && v["github_conflicts"].is_null(), "{v}");
    assert!(v["github_conflicts_unchecked"].as_str().unwrap().contains("info/attributes"), "{v}");
}

/// Git can call a merge a conflict and name no file: one slice splits a directory in two, another
/// adds a file to it. That is no clean merge.
#[test]
fn ice_names_two_slices_that_conflict_in_no_file_git_names() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    git(p, &["init", "-q", "-b", "main"]);
    git(p, &["config", "user.email", "me@x"]);
    git(p, &["config", "user.name", "me"]);
    git(p, &["config", "commit.gpgsign", "false"]);
    for dir in ["d", "x", "y"] {
        std::fs::create_dir(p.join(dir)).unwrap();
    }
    for n in 1..5 {
        std::fs::write(p.join(format!("d/{n}")), format!("file {n}\nline\nmore {n}\nlast {n}\n")).unwrap();
    }
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "base"]);
    git(p, &["checkout", "-qb", "wip"]);
    git(p, &["mv", "d/1", "d/2", "x/"]);
    git(p, &["mv", "d/3", "d/4", "y/"]);
    std::fs::create_dir_all(p.join("d")).unwrap();
    std::fs::write(p.join("d/new"), "new\n").unwrap();
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "wip"]);
    let plan = "[[slice]]\nid='a'\nbase='main'\ntake=['x/1','x/2','y/3','y/4']\n\
                [[slice]]\nid='b'\nbase='main'\ntake=['d/new']\n[fridge]\ntake=[]\n";
    std::fs::write(p.join("plan.toml"), plan).unwrap();
    let (ok, v) = cake_json(p, &["ice"]);
    assert!(ok, "{v}");
    assert_eq!(v["github_conflicts"], serde_json::json!([{"slices": ["a", "b"], "files": []}]));
}

/// When the wip moves past its plan, `crumbs --propose` says which draft slices would claim the new
/// hunks: text only, which ices once someone adds it.
#[test]
fn crumbs_propose_prints_draft_slices_and_leaves_the_plan_alone() {
    let d = repo();
    let p = d.path();
    let tagged = intent("i1", "shared.txt", "Shared changes")
        .replace(r#""kind":"intent""#, r#""kind":"intent","tags":["slice:pr/2"]"#);
    std::fs::write(p.join(".qual"), tagged + "\n").unwrap();
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "records"]);
    let before = "[[slice]]\nid='pr/1'\ntake=['a.txt']\n[fridge]\ntake=['new.txt']\nnever=['.qual']\n";
    std::fs::write(p.join("plan.toml"), before).unwrap();
    let (ok, v) = cake_json(p, &["crumbs", "--propose"]);
    assert!(ok, "{v}");
    assert_eq!(v["slices"], serde_json::json!(["pr/2"]));
    assert_eq!(v["left"], serde_json::json!([]));
    assert_eq!(std::fs::read_to_string(p.join("plan.toml")).unwrap(), before);
    assert!(!p.join("cake.lock").exists());
    let text = format!("{before}{}", v["plan"].as_str().unwrap());
    assert_eq!(cut(&text).slices[1].draft, None);
    std::fs::write(p.join("plan.toml"), text).unwrap();
    let (ok, v) = cake_json(p, &["ice"]);
    assert!(ok, "{v}");
}

/// `cake plan` in a clone of an Empathic repository (origin on github.com/empathic) names the
/// repository in `[meta] repo` and leaves its Nix to the fridge; the draft is iced as written.
#[test]
fn plan_in_an_empathic_clone_keeps_nix_in_the_fridge() {
    let d = repo();
    let p = d.path();
    git(p, &["remote", "add", "origin", "git@github.com:empathic/clax.git"]);
    std::fs::write(p.join("flake.nix"), "{ }\n").unwrap();
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "nix"]);
    let (ok, v) = cake_json(p, &["plan"]);
    assert!(ok, "{v}");
    let text = v["plan"].as_str().unwrap();
    assert!(text.contains("repo = \"empathic/clax\""), "{text}");
    assert!(!text.contains("flake.nix"), "{text}");
    std::fs::write(p.join("plan.toml"), text).unwrap();
    let (ok, v) = cake_json(p, &["ice"]);
    assert!(ok, "{v}");
}

/// The Nix rule is read from the plan, so `serve pr` to an Empathic repository refuses a plan that
/// does not say it is Empathic (no `[meta] repo`, or another one) before GitHub is read or sent
/// anything, even when that plan ices and carries `flake.nix`. An Empathic plan is served, with
/// the Nix left to the fridge.
#[test]
fn serve_pr_to_an_empathic_repository_refuses_a_plan_that_is_not_empathic() {
    let d = repo();
    let p = d.path();
    std::fs::write(p.join("flake.nix"), "{ }\n").unwrap();
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "nix"]);
    // a stand-in gh that logs every call: none may be made
    let log = p.join("gh.log");
    let gh = p.join("gh");
    std::fs::write(
        &gh,
        format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\ncat > /dev/null\nprintf 'HTTP/2.0 404 Not Found\\n\\n{{\"message\":\"Not Found\"}}'\n",
            log.display()
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let plan = |meta: &str| {
        let text =
            format!("{meta}[[slice]]\nid='pr/1'\ntake=['**']\n[fridge]\ntake=[]\n");
        std::fs::write(p.join("plan.toml"), &text).unwrap();
        text
    };
    let serve = |how: &[&str]| {
        cake_bin()
            .current_dir(p)
            .env("CAKE_GH", &gh)
            .args(["serve", "pr", "--repo", ".", "--wip", "wip", "--plan", "plan.toml"])
            .args(["--github-repo", "empathic/clax", "--json"])
            .args(how)
            .output()
            .unwrap()
    };
    for meta in ["", "[meta]\nrepo='bdelanghe/clax'\n"] {
        plan(meta);
        // the plan ices as it is: only the target makes it Empathic
        let (ok, v) = cake_json(p, &["ice"]);
        assert!(ok, "{meta:?}: {v}");
        let hows: [&[&str]; 2] = [&["--github", "gh"], &["--dry-run"]];
        for how in hows {
            let o = serve(how);
            assert!(!o.status.success(), "{meta:?} {how:?}");
            let err = String::from_utf8_lossy(&o.stderr);
            assert!(
                err.contains("Empathic") && err.contains("[meta] repo = \"empathic/clax\""),
                "{meta:?} {how:?}: {err}"
            );
            assert!(
                o.stdout.is_empty(),
                "nothing printed: {}",
                String::from_utf8_lossy(&o.stdout)
            );
        }
    }
    assert!(
        !log.exists(),
        "GitHub was called: {}",
        std::fs::read_to_string(&log).unwrap_or_default()
    );
    // the same plan, Empathic: the dry run is served, and flake.nix is the fridge's
    let text = plan("[meta]\nrepo='empathic/clax'\n");
    let o = serve(&["--dry-run"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["requests"][0]["path"], "/repos/empathic/clax/pulls", "{v}");
    let us = units(p, "main", "wip").unwrap();
    let owners = cake_core::plan::show(&us, &cut(&text)).unwrap();
    let fridge = owners.iter().find(|o| o.owner == "fridge").expect("a fridge");
    assert!(fridge.hunks.iter().any(|h| h.path == "flake.nix"), "{owners:?}");
}

#[test]
fn plan_drafts_a_plan_that_is_iced_as_written() {
    use cake_core::{lock::ice, plan::draft};
    let d = repo();
    let us = units(d.path(), "main", "wip").unwrap();
    let text = draft(&us);
    let c = cut(&text);
    assert!(c.fridge.take.is_empty());
    assert!(ice(d.path(), "main", "wip", &text, &c).is_ok(), "{text}");
    // root files grouped, each path named
    assert!(text.contains("a.txt") && text.contains("new.txt"));
    // every slice its own PR on the trunk (cake plan chains only where cake deps finds a need)
    assert!(
        c.slices.iter().all(|s| s.base.as_deref() == Some("main")),
        "{text}"
    );
    let ws = cake_gh::wants(&c).unwrap();
    assert_eq!(
        ws.chains.len(),
        c.slices.len(),
        "one chain per slice: no stack"
    );
}

#[test]
fn move_sends_one_hunk_to_another_owner_and_the_cake_stays_iced() {
    use cake_core::{lock::ice, plan::move_hunk};
    let d = repo();
    let us = units(d.path(), "main", "wip").unwrap();
    let hunk = us.iter().find(|u| u.path == "shared.txt").unwrap();
    let sel = format!("shared.txt#{}", hunk.id);
    let plan = "[[slice]]\nid='pr/1'\ntake=['a.txt','shared.txt']\n[[slice]]\nid='pr/2'\ntake=['new.txt']\n[fridge]\ntake=[]\n";
    let moved = move_hunk(plan, &sel, "pr/2").unwrap();
    let c = cut(&moved);
    assert!(c.slices[1].take.contains(&sel), "{moved}");
    assert!(ice(d.path(), "main", "wip", &moved, &c).is_ok(), "{moved}");
    // moving it again removes it from where it was
    let back = move_hunk(&moved, &sel, "pr/1").unwrap();
    let c = cut(&back);
    assert!(c.slices[0].take.contains(&sel) && !c.slices[1].take.contains(&sel));
    // the fridge is a valid target
    let fr = move_hunk(&moved, &sel, "fridge").unwrap();
    assert!(cut(&fr).fridge.take.contains(&sel));
    // an unknown owner and a malformed selector are errors
    assert!(move_hunk(plan, &sel, "pr/9").is_err());
    assert!(move_hunk(plan, "shared.txt", "pr/2").is_err());
}

#[test]
fn show_lists_every_owner_with_its_hunks() {
    use cake_core::plan::show;
    let d = repo();
    let us = units(d.path(), "main", "wip").unwrap();
    let c = cut(PLAN);
    let owners = show(&us, &c).unwrap();
    assert_eq!(owners.len(), 2);
    assert_eq!(owners[0].owner, "pr/1");
    assert_eq!(owners[0].hunks.len(), 3, "a.txt once, shared.txt twice");
    assert_eq!(owners[1].owner, "fridge");
    assert_eq!(owners[1].hunks[0].path, "new.txt");
}

#[test]
fn the_cli_has_plan_show_and_move() {
    let d = repo();
    let us = units(d.path(), "main", "wip").unwrap();
    let sel = format!(
        "a.txt#{}",
        us.iter().find(|u| u.path == "a.txt").unwrap().id
    );
    let run = |args: &[&str]| {
        cake_bin()
            .current_dir(d.path())
            .args(args)
            .args([
                "--repo",
                ".",
                "--wip",
                "wip",
                "--plan",
                "plan.toml",
                "--json",
            ])
            .output()
            .unwrap()
    };
    let o = run(&["plan"]);
    assert!(o.status.success());
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    std::fs::write(d.path().join("plan.toml"), v["plan"].as_str().unwrap()).unwrap();
    let o = run(&["show"]);
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["iced"], true, "{v}");
    assert!(v["owners"].as_array().unwrap().len() >= 2);
    let o = run(&["move", &sel, "fridge"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["iced"], true);
    assert!(
        std::fs::read_to_string(d.path().join("plan.toml"))
            .unwrap()
            .contains(&sel)
    );
    assert!(d.path().join("cake.lock").exists(), "move re-ices");
}

#[test]
fn a_closed_stdout_ends_the_verb_quietly() {
    use std::process::Stdio;
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    git(p, &["init", "-q", "-b", "main"]);
    git(p, &["config", "user.email", "t@t"]);
    git(p, &["config", "user.name", "t"]);
    let before: String = (0..6000).map(|i| format!("line{i}\n")).collect();
    std::fs::write(p.join("big.txt"), &before).unwrap();
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "base"]);
    git(p, &["checkout", "-q", "-b", "wip"]);
    let after: String = (0..6000)
        .map(|i| {
            if i % 2 == 0 {
                format!("CHANGED{i}\n")
            } else {
                format!("line{i}\n")
            }
        })
        .collect();
    std::fs::write(p.join("big.txt"), after).unwrap();
    git(p, &["commit", "-qam", "wip"]);
    // ~3000 hunks: the list is far larger than a pipe buffer
    let mut c = cake_bin()
        .current_dir(p)
        .args(["list", "--repo", ".", "--wip", "wip"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(c.stdout.take()); // the reader goes away, as `| head` does
    let o = c.wait_with_output().unwrap();
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(!err.contains("panicked"), "{err}");
    assert!(
        o.status.success(),
        "a closed pipe is not an error: {:?} {err}",
        o.status
    );
}

#[test]
fn a_drafted_fridge_has_no_empty_why_and_slice_ids_never_collide_with_reserved_names() {
    use cake_core::{diff::Unit, plan::draft};
    let u = |path: &str| Unit {
        path: path.into(),
        id: "000000000000".into(),
        header: String::new(),
        body: String::new(),
        whole_file: true,
    };
    let text = draft(&[u("pr/a.md"), u("root/b.rs"), u("top.txt"), u("src/c.rs")]);
    assert!(!text.contains("why"), "{text}");
    let c = cut(&text);
    let ids: Vec<&str> = c.slices.iter().map(|s| s.id.as_str()).collect();
    assert!(!ids.contains(&"pr/pr"), "{ids:?}");
    assert_eq!(
        ids.iter().filter(|i| **i == "pr/root").count(),
        1,
        "{ids:?}"
    );
    let mut sorted = ids.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(sorted.len(), ids.len(), "unique: {ids:?}");
    assert_eq!(ids, ["pr/dir-pr", "pr/dir-root", "pr/src", "pr/root"]);
}

#[test]
fn only_jj_verbs_links_jj_lib() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    for (name, links) in [("jj-verbs", true), ("cake-core", false), ("cake", false)] {
        let t = std::fs::read_to_string(crates.join(name).join("Cargo.toml")).unwrap();
        assert_eq!(t.contains("jj-lib"), links, "{name}/Cargo.toml");
    }
    let root = std::fs::read_to_string(crates.join("../Cargo.toml")).unwrap();
    assert!(
        root.contains("jj-lib = \"=0.46.0\""),
        "jj-lib is pinned exactly"
    );
}

#[test]
fn a_pinned_slice_holds_its_derived_pr_body_still_until_it_is_unpinned() {
    let d = intended();
    let p = d.path();
    std::fs::write(
        p.join("plan.toml"),
        "[[slice]]\nid='pr/1'\ntake=['a.txt']\n[[slice]]\nid='pr/2'\ntake=['shared.txt','new.txt']\n[fridge]\ntake=[]\nnever=['.qual']\n",
    )
    .unwrap();
    let cake = |a: &[&str]| {
        cake_bin()
            .current_dir(p)
            .args(a)
            .args(["--wip", "wip", "--plan", "plan.toml"])
            .output()
            .unwrap()
    };
    let serve = || {
        let o = cake(&["serve", "pr", "--github-repo", "o/r", "--dry-run", "--json"]);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        serde_json::from_slice::<serde_json::Value>(&o.stdout).unwrap()
    };
    let v = serve();
    assert!(
        v["requests"][0]["body"].get("draft").is_none(),
        "every PR is opened ready"
    );
    // pin: ice --check holds pr/1's PR body still
    assert!(cake(&["ice"]).status.success());
    let o = cake(&["plate", "pr/1"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(String::from_utf8_lossy(&o.stdout).contains("pr/1: plated at tree"));
    assert!(serve()["requests"][0]["body"].get("draft").is_none(), "pinned is ready for review");
    assert!(cake(&["ice", "--check"]).status.success());
    // pr/1's intent gains a check, changing the pinned body and failing ice --check.
    let q = [
        r#"{"metabox":"1","type":"annotation","subject":"a.txt","issuer":"seat:t","created_at":"2026-12-02T00:00:00Z","id":"i1","body":{"kind":"intent","summary":"A changes","detail":"check: grep -Fx A5 a.txt"}}"#.to_string(),
        intent("i2", "shared.txt", "Shared changes"),
        intent("i3", "new.txt", "New file"),
    ]
    .join("\n");
    std::fs::write(p.join(".qual"), q + "\n").unwrap();
    git(p, &["add", ".qual"]);
    git(p, &["commit", "-qm", "intent moves"]);
    assert!(cake(&["ice"]).status.success());
    let o = cake(&["ice", "--check"]);
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("pr/1: pinned, but its PR body changed"));
    // unplated (by its first name, unpin), it is free again
    assert!(cake(&["unpin", "pr/1"]).status.success());
    assert!(cake(&["ice", "--check"]).status.success());
    assert!(!p.join("cake.pins").exists(), "no pins, no file");
}

#[test]
fn expect_plan_refuses_unless_the_requests_are_the_approved_ones() {
    let d = intended();
    let p = d.path();
    std::fs::write(p.join("plan.toml"), "[[slice]]\nid='pr/1'\ntake=['a.txt']\n[[slice]]\nid='pr/2'\ntake=['shared.txt','new.txt']\n[fridge]\ntake=[]\nnever=['.qual']\n").unwrap();
    let run = |extra: &[&str]| {
        cake_bin()
            .current_dir(p)
            .args([
                "serve",
                "pr",
                "--wip",
                "wip",
                "--plan",
                "plan.toml",
                "--github-repo",
                "o/r",
                "--dry-run",
                "--json",
                "--only",
                "pr/1",
            ])
            .args(extra)
            .output()
            .unwrap()
    };
    let o = run(&[]);
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let sha = v["plan_sha256"].as_str().unwrap().to_string();
    assert_eq!(sha.len(), 64);
    assert!(run(&["--expect-plan", &sha]).status.success());
    // the plan moves (pr/1 takes shared.txt too): the approved hash no longer matches, nothing is served
    std::fs::write(p.join("plan.toml"), "[[slice]]\nid='pr/1'\ntake=['a.txt','shared.txt']\n[[slice]]\nid='pr/2'\ntake=['new.txt']\n[fridge]\ntake=[]\nnever=['.qual']\n").unwrap();
    let o = run(&["--expect-plan", &sha]);
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("the plan changed since it was approved"));
}

/// `--expect-plan "$SHA"` with SHA unset is `--expect-plan ""`, and unquoted it is a bare
/// `--expect-plan`: neither may read as "no gate", and a bare `--only` may not read as "every slice".
#[test]
fn a_gate_flag_given_without_a_value_refuses_instead_of_opening_the_gate() {
    let d = repo();
    let p = d.path();
    std::fs::write(p.join("plan.toml"), "[[slice]]\nid='pr/1'\ntake=['a.txt']\n[[slice]]\nid='pr/2'\ntake=['shared.txt','new.txt']\n[fridge]\ntake=[]\n").unwrap();
    let run = |verb: &[&str], extra: &[&str]| {
        cake_bin()
            .current_dir(p)
            .args(verb)
            .args(["--wip", "wip", "--plan", "plan.toml", "--json"])
            .args(extra)
            .output()
            .unwrap()
    };
    let serve = ["serve", "pr", "--github-repo", "o/r", "--dry-run"];
    assert!(run(&serve, &[]).status.success(), "the plan serves");
    for extra in [
        &["--expect-plan", ""][..],
        &["--expect-plan"][..],
        &["--only", "pr/1", "--expect-plan"][..],
        &["--only"][..],
    ] {
        let o = run(&serve, extra);
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(!o.status.success(), "{extra:?} was served: {}", String::from_utf8_lossy(&o.stdout));
        assert!(err.contains("is given without a value"), "{extra:?}: {err}");
    }
    // bake --only with no slice named must not bake (and with --apply, re-point) every branch
    let o = run(&["bake"], &["--only"]);
    assert!(!o.status.success(), "{}", String::from_utf8_lossy(&o.stdout));
    assert!(String::from_utf8_lossy(&o.stderr).contains("--only is given without a value"));
    // an empty gate command is not "no gate" on bake or fix, and fix --only needs its slice
    for (verb, extra) in [
        ("bake", &["--gate-cmd", ""][..]),
        ("bake", &["--gate-cmd"][..]),
        ("fix", &["--gate-cmd", ""][..]),
        ("fix", &["--gate-cmd"][..]),
        ("fix", &["--only"][..]),
    ] {
        let o = run(&[verb], extra);
        assert!(!o.status.success(), "{verb} {extra:?}: {}", String::from_utf8_lossy(&o.stdout));
        assert!(
            String::from_utf8_lossy(&o.stderr).contains("is given without a value"),
            "{verb} {extra:?}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
    }
}

#[test]
fn only_serves_one_slice_of_the_whole_plan_and_keeps_its_place() {
    let d = intended();
    std::fs::write(d.path().join("plan.toml"), "[[slice]]\nid='pr/1'\nreviewers=['octo']\ntake=['a.txt']\n[[slice]]\nid='pr/2'\ntake=['shared.txt','new.txt']\n[fridge]\ntake=[]\nnever=['.qual']\n").unwrap();
    let run = |extra: &[&str]| {
        let o = cake_bin()
            .current_dir(d.path())
            .args([
                "serve",
                "pr",
                "--wip",
                "wip",
                "--plan",
                "plan.toml",
                "--github-repo",
                "o/r",
                "--dry-run",
                "--json",
            ])
            .args(extra)
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        serde_json::from_slice::<serde_json::Value>(&o.stdout).unwrap()
    };
    let all = run(&[]);
    // pr/1's reviewer is not asked yet: people wait until a PR's checks pass
    assert_eq!(
        but_labels(&all).len(),
        5,
        "2 PRs, the stack, and 2 Stack-line edits"
    );
    assert_eq!(
        all["requests"].as_array().unwrap().len(),
        7,
        "and each PR's cake label"
    );
    let one = run(&["--only", "pr/1"]);
    let reqs = &but_labels(&one);
    let paths: Vec<&str> = reqs.iter().map(|r| r["path"].as_str().unwrap()).collect();
    assert_eq!(paths, ["/repos/o/r/pulls"]);
    assert_eq!(
        reqs[0]["body"]["title"], "A changes",
        "its place in the whole plan"
    );
}

#[test]
fn a_plan_with_static_pr_values_is_refused_naming_the_slice_and_the_key() {
    let d = intended();
    std::fs::write(d.path().join("plan.toml"), "[[slice]]\nid='pr/1'\noutcome='A5 is kept'\ntake=['a.txt']\n[[slice]]\nid='pr/2'\ntitle='two'\nprose='by hand'\ntake=['shared.txt','new.txt']\n[fridge]\ntake=[]\nnever=['.qual']\n").unwrap();
    for verb in [
        &["serve", "pr", "--github-repo", "o/r", "--dry-run", "--json"][..],
        &["ice", "--check"][..],
    ] {
        let o = cake_bin()
            .current_dir(d.path())
            .args(verb)
            .args(["--wip", "wip", "--plan", "plan.toml"])
            .output()
            .unwrap();
        assert!(!o.status.success(), "{verb:?}");
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(
            err.contains("static PR values (pr/1: outcome, pr/2: title, pr/2: prose)"),
            "{verb:?}: {err}"
        );
        assert!(err.contains("intent record"), "{verb:?}: {err}");
    }
}

#[test]
fn a_derived_pr_cites_each_qual_as_its_record_id_at_the_commit_that_wrote_it() {
    let d = intended();
    let p = d.path();
    let wrote = String::from_utf8(
        Command::new("git").current_dir(p).args(["rev-parse", "HEAD"]).output().unwrap().stdout,
    )
    .unwrap()
    .trim()
    .to_string();
    std::fs::write(p.join("plan.toml"), "[[slice]]\nid='pr/1'\ntake=['a.txt']\n[[slice]]\nid='pr/2'\ntake=['shared.txt','new.txt']\n[fridge]\ntake=[]\nnever=['.qual']\n").unwrap();
    let o = cake_bin()
        .current_dir(p)
        .args(["serve", "pr", "--wip", "wip", "--plan", "plan.toml", "--github-repo", "o/r", "--dry-run", "--json"])
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let one = v["bodies"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["slice"] == "pr/1")
        .expect("pr/1's fields");
    assert_eq!(one["pins"], serde_json::json!([format!("i1@{wrote}")]), "{v}");
    let body = one["body"].as_str().unwrap();
    assert_eq!(
        body,
        cake_core::derive::sign(format!(
            "quality:pr/1 · record i1\n\
             Touches `a.txt`.\n\
             Stack: on `main`, under `cake/pr/2`.\n",
        ))
    );
}

#[test]
fn serve_pr_dry_run_prints_the_requests_and_sends_nothing() {
    let d = repo();
    std::fs::write(d.path().join("plan.toml"), "[[slice]]\nid='pr/1'\ntake=['a.txt']\n[[slice]]\nid='pr/2'\ntake=['shared.txt','new.txt']\n[fridge]\ntake=[]\n").unwrap();
    let run = |extra: &[&str]| {
        cake_bin()
            .current_dir(d.path())
            .args([
                "serve",
                "pr",
                "--repo",
                ".",
                "--wip",
                "wip",
                "--plan",
                "plan.toml",
                "--json",
            ])
            .args(extra)
            .output()
            .unwrap()
    };
    let o = run(&["--github-repo", "o/r", "--dry-run"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let reqs = but_labels(&v);
    assert_eq!(reqs.len(), 3, "2 PRs + 1 stack");
    assert_eq!(
        v["requests"].as_array().unwrap().len(),
        5,
        "and each PR's cake label"
    );
    assert_eq!(reqs[2]["path"], "/repos/o/r/stacks");
    assert_eq!(v["iced"], true, "serve pr checks the cake is iced first");
    // without --dry-run the real path is not built: it must refuse, not guess
    let o = run(&["--github-repo", "o/r"]);
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("--dry-run"));
    // a cake that is not iced is not served
    std::fs::write(
        d.path().join("plan.toml"),
        "[[slice]]\nid='pr/1'\ntake=['a.txt']\n[fridge]\ntake=[]\n",
    )
    .unwrap();
    let o = run(&["--github-repo", "o/r", "--dry-run"]);
    assert!(!o.status.success());
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("not iced"),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
}

#[test]
fn serve_pr_update_keeps_open_prs_names_differences_and_compares_branch_trees() {
    let d = intended();
    let p = d.path();
    std::fs::write(p.join("plan.toml"), "[[slice]]\nid='pr/1'\ntake=['a.txt']\n[[slice]]\nid='pr/2'\ntake=['shared.txt','new.txt']\n[fridge]\ntake=[]\nnever=['.qual']\n").unwrap();
    // what is open: pr/1's PR, on a fakehub (its replies follow the published shapes)
    let mut f = cake_gh::Fake::default();
    f.handle(
        "POST",
        "/repos/o/r/pulls",
        serde_json::json!({"head": "cake/pr/1", "base": "main", "title": "A changes", "body": ""}),
    )
    .unwrap();
    let (_, open) = f
        .handle(
            "GET",
            "/repos/o/r/pulls?state=open",
            serde_json::Value::Null,
        )
        .unwrap();
    std::fs::write(p.join("open.json"), open.to_string()).unwrap();
    // origin/cake/pr/1 holds exactly pr/1's tree; origin/cake/pr/2 is missing
    let lock = cake_bin()
        .current_dir(p)
        .args(["ice", "--wip", "wip", "--plan", "plan.toml", "--json"])
        .output()
        .unwrap();
    let lock: serde_json::Value = serde_json::from_slice(&lock.stdout).unwrap();
    let tree = lock["steps"][0]["tree"].as_str().unwrap();
    let c = Command::new("git")
        .current_dir(p)
        .args(["commit-tree", tree, "-m", "pr/1"])
        .output()
        .unwrap();
    let c = String::from_utf8(c.stdout).unwrap();
    git(
        p,
        &["update-ref", "refs/remotes/origin/cake/pr/1", c.trim()],
    );
    let o = cake_bin()
        .current_dir(p)
        .args([
            "serve",
            "pr",
            "--wip",
            "wip",
            "--plan",
            "plan.toml",
            "--github-repo",
            "o/r",
            "--dry-run",
            "--update",
            "--open",
            "open.json",
            "--remote",
            "origin",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let reqs = but_labels(&v);
    let paths: Vec<&str> = reqs.iter().map(|r| r["path"].as_str().unwrap()).collect();
    // Patch the drifted body, create pr/2, make the stack, then link pr/2 from pr/1.
    assert_eq!(
        paths,
        [
            "/repos/o/r/pulls/1",
            "/repos/o/r/pulls",
            "/repos/o/r/stacks",
            "/repos/o/r/pulls/1",
        ],
        "{v}"
    );
    assert!(
        !reqs[0]["body"]["body"].as_str().unwrap().is_empty(),
        "the body derived from pr/1's intent record"
    );
    assert_eq!(reqs[1]["body"]["base"], "cake/pr/1");
    assert!(
        reqs[1]["body"]["body"]
            .as_str()
            .unwrap()
            .contains("Stack: on #1.\n"),
        "{v}"
    );
    assert_eq!(
        reqs[2]["body"]["pull_requests"],
        serde_json::json!([1, {"$pr": "pr/2"}]),
        "the open PR keeps its number"
    );
    let fields: Vec<&str> = v["differences"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["field"].as_str().unwrap())
        .collect();
    // the open PR was cut before every PR carried the cake label: it gets it
    assert_eq!(fields, ["body", "labels", "pr", "stack"]);
    let states: Vec<&str> = v["branches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["state"].as_str().unwrap())
        .collect();
    assert_eq!(states, ["same", "missing"]);
    // --update with neither --open nor --github has nothing to compare against
    let o = cake_bin()
        .current_dir(p)
        .args([
            "serve",
            "pr",
            "--wip",
            "wip",
            "--plan",
            "plan.toml",
            "--github-repo",
            "o/r",
            "--dry-run",
            "--update",
        ])
        .output()
        .unwrap();
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("--open"));
}

#[test]
fn a_branch_github_rewrote_with_the_same_tree_is_reconciled_and_a_different_tree_is_not() {
    let d = intended();
    let p = d.path();
    std::fs::write(
        p.join("plan.toml"),
        "[[slice]]\nid='pr/1'\ntake=['a.txt','shared.txt','new.txt']\n[fridge]\ntake=[]\nnever=['.qual']\n",
    )
    .unwrap();
    let cake = |a: &[&str], gh: &Path| {
        cake_bin()
            .current_dir(p)
            .env("CAKE_GH", gh)
            .args(a)
            .args(["--wip", "wip", "--plan", "plan.toml"])
            .output()
            .unwrap()
    };
    let o = cake(&["bake", "--apply", "--json"], Path::new("gh"));
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let baked: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let tree = baked["branches"][0]["tree"].as_str().unwrap().to_string();
    // a stand-in gh: the branch is on GitHub at ANOTHER commit (rewritten server side) with `tree`
    let gh_for = |tree: &str| {
        let gh = p.join(format!("gh-{}", &tree[..8]));
        std::fs::write(
            &gh,
            format!(
                "#!/bin/sh\ncat > /dev/null\ncase \"$*\" in\n *rules/branches/*) printf 'HTTP/2.0 200 OK\\n\\n[]' ;;\n *branches/*) printf 'HTTP/2.0 200 OK\\n\\n{{\"commit\":{{\"sha\":\"0000000000000000000000000000000000000001\",\"commit\":{{\"tree\":{{\"sha\":\"{tree}\"}}}}}}}}' ;;\n *) printf 'HTTP/2.0 201 Created\\n\\n{{\"number\":7}}' ;;\nesac\n"
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
        gh
    };
    let serve = ["serve", "pr", "--github-repo", "o/r", "--github", "gh"];
    let o = cake(&serve, &gh_for(&tree));
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(String::from_utf8_lossy(&o.stdout).contains("pr/1 -> PR #7"));
    let o = cake(&serve, &gh_for("ffffffffffffffffffffffffffffffffffffffff"));
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("nothing was sent"));
}

#[test]
fn serve_pr_json_is_one_json_document_when_it_posts_the_cake_slice_proof() {
    // signed-serve parses `serve pr --json`'s stdout; the proof line it posts after sending once
    // went to stdout ahead of the JSON, so every signed serve failed after its first slice
    let d = intended();
    let p = d.path();
    std::fs::write(
        p.join("plan.toml"),
        "[[slice]]\nid='pr/1'\ntake=['a.txt','shared.txt','new.txt']\n[fridge]\ntake=[]\nnever=['.qual']\n",
    )
    .unwrap();
    let o = cake_bin()
        .current_dir(p)
        .args(["bake", "--apply", "--json", "--wip", "wip", "--plan", "plan.toml"])
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let baked: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let tree = baked["branches"][0]["tree"].as_str().unwrap().to_string();
    let head = "0000000000000000000000000000000000000001";
    let gh = p.join("gh");
    std::fs::write(
        &gh,
        format!(
            "#!/bin/sh\ncat > /dev/null\ncase \"$*\" in\n *graphql*) printf 'HTTP/2.0 200 OK\\n\\n{{\"data\":{{\"repository\":{{\"pullRequest\":{{\"headRefOid\":\"{head}\",\"commits\":{{\"totalCount\":1,\"nodes\":[{{\"commit\":{{\"oid\":\"{head}\",\"message\":\"one\",\"signature\":{{\"isValid\":false}}}}}}]}}}}}}}}}}' ;;\n *rules/branches/*) printf 'HTTP/2.0 200 OK\\n\\n[]' ;;\n *branches/*) printf 'HTTP/2.0 200 OK\\n\\n{{\"commit\":{{\"sha\":\"{head}\",\"commit\":{{\"tree\":{{\"sha\":\"{tree}\"}}}}}}}}' ;;\n *) printf 'HTTP/2.0 201 Created\\n\\n{{\"number\":7}}' ;;\nesac\n"
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let o = cake_bin()
        .current_dir(p)
        .env("CAKE_GH", &gh)
        .args(["serve", "pr", "--github-repo", "o/r", "--github", "gh", "--json"])
        .args(["--wip", "wip", "--plan", "plan.toml"])
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(o.status.success(), "{err}");
    // the proof was posted, and said on stderr
    assert!(err.contains("o/r#7") && err.contains("cake/slice"), "{err}");
    let out: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap_or_else(|e| {
        panic!(
            "stdout is not one JSON document ({e}): {}",
            String::from_utf8_lossy(&o.stdout)
        )
    });
    assert_eq!(out["served"][0]["pr"], 7);
}

/// `cake prove --dry-run` in the fixture's checkout, against a fake gh whose pull request #7 has
/// one commit naming slice `named`, with tree `tree`: its exit status and stdout.
fn prove_against(p: &std::path::Path, named: &str, tree: &str) -> (bool, String) {
    let head = "0000000000000000000000000000000000000001";
    let gh = p.join("gh");
    std::fs::write(
        &gh,
        format!(
            "#!/bin/sh\ncat > /dev/null\ncase \"$*\" in\n *graphql*) printf 'HTTP/2.0 200 OK\\n\\n{{\"data\":{{\"repository\":{{\"pullRequest\":{{\"headRefOid\":\"{head}\",\"commits\":{{\"totalCount\":1,\"nodes\":[{{\"commit\":{{\"oid\":\"{head}\",\"message\":\"one\\\\n\\\\nCake-Slice: {named}\",\"tree\":{{\"oid\":\"{tree}\"}},\"signature\":null}}}}]}}}}}}}}}}' ;;\n *) printf 'HTTP/2.0 500 Nope\\n\\n{{}}' ;;\nesac\n"
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let o = cake_bin()
        .current_dir(p)
        .env("CAKE_GH", &gh)
        .args(["prove", "--github-repo", "o/r", "--pr", "7", "--dry-run"])
        .args(["--wip", "wip", "--plan", "plan.toml"])
        .output()
        .unwrap();
    let out = String::from_utf8_lossy(&o.stdout).to_string();
    assert!(out.contains("not posted (dry run)"), "{out}{}", String::from_utf8_lossy(&o.stderr));
    (o.status.success(), out)
}

/// One cut, one verb: `bake` ices, counts and bakes, and says so: the plan's sha256 (the one `ice`
/// locks), the slice commits, and the cut's invariant, every base..wip line in exactly one owner.
#[test]
fn bake_reports_the_plan_hash_the_slice_commits_and_every_line_in_one_owner() {
    let d = intended();
    let p = d.path();
    std::fs::write(
        p.join("plan.toml"),
        "[[slice]]\nid='pr/1'\ntake=['a.txt','shared.txt']\n[[slice]]\nid='pr/2'\ntake=['new.txt']\n[fridge]\ntake=[]\nnever=['.qual']\n",
    )
    .unwrap();
    let cake = |a: &[&str]| {
        cake_bin()
            .current_dir(p)
            .args(a)
            .args(["--wip", "wip", "--plan", "plan.toml"])
            .output()
            .unwrap()
    };
    let o = cake(&["bake", "--json"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let baked: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let hash = baked["plan_sha256"].as_str().unwrap();
    assert_eq!(hash.len(), 64, "{baked}");
    // the same hash `ice` writes into the lock
    let o = cake(&["ice", "--lock", "cake.lock"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let lock = std::fs::read_to_string(p.join("cake.lock")).unwrap();
    assert!(lock.contains(&format!("plan_sha256 = \"{hash}\"")), "{lock}");
    let c = &baked["coverage"];
    let held: Vec<(&str, u64)> = c["held"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| (h["owner"].as_str().unwrap(), h["lines"].as_u64().unwrap()))
        .collect();
    assert_eq!(held.iter().map(|(o, _)| *o).collect::<Vec<_>>(), ["pr/1", "pr/2", "fridge"]);
    assert!(held[0].1 > 0 && held[1].1 > 0, "{c}");
    assert_eq!(held.iter().map(|(_, n)| n).sum::<u64>(), c["lines"].as_u64().unwrap(), "{c}");
    assert_eq!(c["left_over"], 0);
    assert_eq!(c["each_line_in_one_owner"], true);
    let commits: Vec<&str> = baked["branches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["commit"].as_str().unwrap())
        .collect();
    assert_eq!(commits.len(), 2);
    // the text says the same, in one line each
    let o = cake(&["bake"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(out.contains(&format!("plan sha256 {hash} ")), "{out}");
    assert!(out.contains("each in exactly one owner (pr/1 "), "{out}");
    assert!(out.contains("; 0 left over"), "{out}");
    for c in commits {
        assert!(out.contains(&c[..12]), "{out}");
    }
}

#[test]
fn cake_slice_passes_a_head_only_when_its_tree_is_the_slice_the_plan_bakes() {
    let d = intended();
    let p = d.path();
    std::fs::write(
        p.join("plan.toml"),
        "[[slice]]\nid='pr/1'\ntake=['a.txt','shared.txt','new.txt']\n[fridge]\ntake=[]\nnever=['.qual']\n",
    )
    .unwrap();
    let o = cake_bin()
        .current_dir(p)
        .args(["bake", "--json", "--wip", "wip", "--plan", "plan.toml"])
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let baked: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let tree = baked["branches"][0]["tree"].as_str().unwrap().to_string();

    // the baked tree, unsigned: it passes, and says what it checked
    let (ok, out) = prove_against(p, "pr/1", &tree);
    assert!(ok, "{out}");
    assert!(out.contains("cake/slice success: tree is slice pr/1 at wip"), "{out}");

    // the trailer names the slice but the tree is not its tree: it fails, naming the paths
    let other = String::from_utf8(
        std::process::Command::new("git").arg("-C").arg(p).args(["rev-parse", "main^{tree}"]).output().unwrap().stdout,
    )
    .unwrap();
    let (ok, out) = prove_against(p, "pr/1", other.trim());
    assert!(!ok, "{out}");
    assert!(out.contains("cake/slice failure: tree is not slice pr/1 at wip"), "{out}");
    assert!(out.contains("a.txt"), "the paths that differ are named: {out}");

    // a slice the plan does not have fails
    let (ok, out) = prove_against(p, "pr/9", &tree);
    assert!(!ok, "{out}");
    assert!(out.contains("names slice pr/9, which the plan at wip"), "{out}");
}

/// One intent record for slice `slice`, about registry name `subject`, tagged with `tags`.
fn claimed_intent(id: &str, slice: &str, subject: &str, tags: &str) -> String {
    format!(
        r#"{{"metabox":"1","type":"annotation","subject":"{subject}","issuer":"seat:t","created_at":"2026-12-18T00:00:00Z","id":"{id}","body":{{"kind":"intent","summary":"Slice {slice}","tags":["slice:{slice}"{tags}]}}}}"#
    )
}

#[test]
fn cake_type_proves_a_docs_claim_from_the_intent_against_the_slice_diff() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    git(p, &["init", "-q", "-b", "main"]);
    git(p, &["config", "user.email", "t@t"]);
    git(p, &["config", "user.name", "t"]);
    std::fs::create_dir_all(p.join("docs")).unwrap();
    std::fs::create_dir_all(p.join("src")).unwrap();
    std::fs::write(p.join("docs/guide.md"), "# Guide\nold\n").unwrap();
    std::fs::write(p.join("src/lib.rs"), "pub fn a() {}\n").unwrap();
    std::fs::write(p.join("src/other.rs"), "pub fn b() {}\n").unwrap();
    // the domains and the subjects are the repo's own names
    std::fs::write(
        p.join(".qualifier-names.json"),
        r#"{"change":{"docs":{"$value":[{"type":"file","path":"docs/guide.md"}]},"test":{"$value":[{"type":"file","path":"src/other.rs"}]}},
            "guide":{"$value":[{"type":"file","path":"docs/guide.md"}]},
            "code":{"$value":[{"type":"file","path":"src/lib.rs"}]},
            "other":{"$value":[{"type":"file","path":"src/other.rs"}]}}"#,
    )
    .unwrap();
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "base"]);
    git(p, &["checkout", "-q", "-b", "wip"]);
    std::fs::write(p.join("docs/guide.md"), "# Guide\nnew\n").unwrap();
    std::fs::write(p.join("src/lib.rs"), "pub fn a() { }\n").unwrap();
    std::fs::write(p.join("src/other.rs"), "pub fn b() { }\n").unwrap();
    std::fs::write(
        p.join(".qual"),
        [
            claimed_intent("i-docs", "pr/docs", "guide", r#","change:docs""#),
            // a code line claimed as docs: the claim is the intent's, so the diff fails it
            claimed_intent("i-code", "pr/code", "code", r#","change:docs""#),
            claimed_intent("i-other", "pr/other", "other", r#","change:refactor""#),
        ]
        .join("\n")
            + "\n",
    )
    .unwrap();
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "wip"]);
    std::fs::write(
        p.join("plan.toml"),
        "[[slice]]\nid='pr/docs'\ntake=['docs/guide.md']\n[[slice]]\nid='pr/code'\ntake=['src/lib.rs']\n[[slice]]\nid='pr/other'\ntake=['src/other.rs']\n[fridge]\ntake=[]\nnever=['.qual']\n",
    )
    .unwrap();
    let o = cake_bin()
        .current_dir(p)
        .args(["bake", "--json", "--wip", "wip", "--plan", "plan.toml"])
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let baked: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let tree = |slice: &str| {
        baked["branches"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["slice"] == slice)
            .unwrap_or_else(|| panic!("{slice} in {baked}"))["tree"]
            .as_str()
            .unwrap()
            .to_string()
    };

    let (ok, out) = prove_against(p, "pr/docs", &tree("pr/docs"));
    assert!(ok, "{out}");
    assert!(out.contains("cake/slice success: tree is slice pr/docs at wip"), "{out}");
    assert!(out.contains("cake/type success: claimed docs holds (not posted (dry run))"), "{out}");

    let (ok, out) = prove_against(p, "pr/code", &tree("pr/code"));
    assert!(!ok, "a broken claim fails the proof: {out}");
    assert!(out.contains("cake/slice success"), "{out}");
    assert!(
        out.contains("cake/type failure: claimed docs, but 2 lines are outside change.docs: src/lib.rs:-1, src/lib.rs:+1"),
        "{out}"
    );

    // a type proven by runs is pending, and pending is not a failure
    let (ok, out) = prove_against(p, "pr/other", &tree("pr/other"));
    assert!(ok, "{out}");
    assert!(out.contains("cake/type pending: claimed refactor; runs not built yet"), "{out}");
}

#[test]
fn serve_pr_stops_when_a_slice_branch_requires_signed_commits() {
    let d = intended();
    let p = d.path();
    std::fs::write(p.join("plan.toml"), "[[slice]]\nid='pr/1'\ntake=['a.txt','shared.txt','new.txt']\n[fridge]\ntake=[]\nnever=['.qual']\n").unwrap();
    // the rules reply is recorded: a bdelanghe/cake branch whose ruleset requires signatures
    let rules = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(
        "../cake-gh/tests/golden/github/rules/bdelanghe-cake-golden-required-signatures.json",
    );
    let log = p.join("gh.log");
    let gh = p.join("gh");
    std::fs::write(
        &gh,
        format!(
            "#!/bin/sh\necho \"$*\" >> '{log}'\ncat > /dev/null\ncase \"$*\" in\n *rules/branches/*) printf 'HTTP/2.0 200 OK\\n\\n'; cat '{rules}' ;;\n *) printf 'HTTP/2.0 201 Created\\n\\n{{\"number\":7}}' ;;\nesac\n",
            log = log.display(),
            rules = rules.display()
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let run = |extra: &[&str]| {
        cake_bin()
            .current_dir(p)
            .env("CAKE_GH", &gh)
            .args([
                "serve",
                "pr",
                "--wip",
                "wip",
                "--plan",
                "plan.toml",
                "--github-repo",
                "o/r",
                "--github",
                "gh",
            ])
            .args(extra)
            .output()
            .unwrap()
    };
    // a dry run warns and still prints the requests
    let o = run(&["--dry-run"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(String::from_utf8_lossy(&o.stderr).contains("cake/pr/1:"));
    assert!(String::from_utf8_lossy(&o.stderr).contains("requires signed commits"));
    // a send stops before anything but GETs
    let o = run(&[]);
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("cake's are unsigned"));
    let calls = std::fs::read_to_string(&log).unwrap();
    assert!(
        calls.lines().all(|l| l.starts_with("api -X GET ")),
        "{calls}"
    );
}

#[test]
fn serve_pr_to_github_sends_nothing_until_every_slice_branch_is_pushed() {
    let d = intended();
    let p = d.path();
    std::fs::write(p.join("plan.toml"), "[[slice]]\nid='pr/1'\ntake=['a.txt']\n[[slice]]\nid='pr/2'\ntake=['shared.txt','new.txt']\n[fridge]\ntake=[]\nnever=['.qual']\n").unwrap();
    // a stand-in gh: every GET answers 404 (no PRs, no branches) and every call is logged
    let log = p.join("gh.log");
    let gh = p.join("gh");
    std::fs::write(
        &gh,
        format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\ncat > /dev/null\ncase \"$*\" in\n *rules/branches/*) printf 'HTTP/2.0 200 OK\\n\\n[]' ;;\n *) printf 'HTTP/2.0 404 Not Found\\n\\n{{\"message\":\"Not Found\"}}' ;;\nesac\n",
            log.display()
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let o = cake_bin()
        .current_dir(p)
        .env("CAKE_GH", &gh)
        .args([
            "serve",
            "pr",
            "--wip",
            "wip",
            "--plan",
            "plan.toml",
            "--github-repo",
            "o/r",
            "--github",
            "gh",
        ])
        .output()
        .unwrap();
    assert!(!o.status.success());
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("cake/pr/1: not on GitHub (404)"), "{err}");
    assert!(
        err.contains("push the slice branches first: nothing was sent"),
        "{err}"
    );
    let calls = std::fs::read_to_string(&log).unwrap();
    assert!(
        calls.lines().all(|l| l.starts_with("api -X GET ")),
        "{calls}"
    );
}

#[test]
fn serve_pr_renders_fields_from_qualifier_records_and_holds_a_slice_with_no_intent() {
    let d = repo();
    let p = d.path();
    // pr/2's files carry an intent (and a claim); pr/1's (a.txt) carry none: it is held
    let q = [
        intent("int2", "new.txt", "Add the new file"),
        r#"{"metabox":"1","type":"annotation","subject":"shared.txt:2","issuer":"seat:t","created_at":"2026-12-02T00:00:01Z","id":"pass9","body":{"kind":"pass","summary":"S2 checked","ref":"git:abc","tags":["slice:pr/2"]}}"#.to_string(),
        // on pr/2's file but not tagged for it: an old claim, not this slice's
        r#"{"metabox":"1","type":"annotation","subject":"shared.txt","issuer":"seat:t","created_at":"2026-12-02T00:00:02Z","id":"old7","body":{"kind":"concern","summary":"an unrelated old worry"}}"#.to_string(),
    ]
    .join("\n");
    std::fs::write(p.join(".qual"), q + "\n").unwrap();
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "intents"]);
    std::fs::write(p.join("plan.toml"), "[[slice]]\nid='pr/1'\ntake=['a.txt']\n[[slice]]\nid='pr/2'\ntake=['shared.txt','new.txt']\n[fridge]\ntake=[]\nnever=['.qual']\n").unwrap();
    let log = p.join("gh.log");
    let gh = p.join("gh");
    std::fs::write(
        &gh,
        format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\ncat > /dev/null\nprintf 'HTTP/2.0 200 OK\\n\\n[]'\n",
            log.display()
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let serve = |extra: &[&str]| {
        let mut a = vec!["serve", "pr", "--wip", "wip", "--plan", "plan.toml", "--github-repo", "o/r"];
        a.extend_from_slice(extra);
        cake_bin()
            .current_dir(p)
            .env("CAKE_GH", &gh)
            .args(&a)
            .output()
            .unwrap()
    };
    // sending: refused, naming the slice with no intent, before any call to GitHub
    let o = serve(&["--github", "gh"]);
    assert!(!o.status.success());
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("never hand-typed"), "{err}");
    assert!(err.contains("pr/1 has no intent record"), "{err}");
    assert!(!err.contains("pr/2"), "a rendered slice is not named: {err}");
    assert!(err.contains("nothing was sent"), "{err}");
    assert!(!log.exists(), "GitHub was called");
    // a dry run still prints the requests, and says the send would be refused
    let o = serve(&["--dry-run"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(String::from_utf8_lossy(&o.stderr).contains("refused when sent"));
    // --only a rendered slice is not held back by another slice
    let o = serve(&["--only", "pr/2", "--dry-run"]);
    assert!(!String::from_utf8_lossy(&o.stderr).contains("refused when sent"));
    // --derived-only: the slice with no intent is held back and named, the other one is served
    let o = serve(&["--derived-only", "--dry-run", "--json"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("held back") && err.contains("pr/1"), "{err}");
    assert!(!err.contains("refused when sent"), "{err}");
    let out: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    // the dry run names the slice with no intent record, so a page can say it would not be sent
    assert_eq!(out["held"], serde_json::json!(["pr/1"]));
    let two = out["bodies"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["slice"] == "pr/2")
        .expect("pr/2's fields");
    assert_eq!(two["title"], "Add the new file");
    let body = two["body"].as_str().unwrap();
    assert_eq!(
        body,
        cake_core::derive::sign(format!(
            "quality:pr/2 · record int2\n\
             Touches `new.txt` and `shared.txt`.\n\
             Stack: on `cake/pr/1`.\n",
        ))
    );
}

#[test]
fn serve_links_a_three_slice_stack_once_on_fakehub() {
    use serde_json::Value;

    let d = intended();
    let p = d.path();
    std::fs::write(
        p.join("plan.toml"),
        "[[slice]]\nid='pr/1'\ntake=['a.txt']\n\
         [[slice]]\nid='pr/2'\ntake=['shared.txt']\n\
         [[slice]]\nid='pr/3'\ntake=['new.txt']\n\
         [fridge]\ntake=[]\nnever=['.qual']\n",
    )
    .unwrap();
    let serve = |extra: &[&str]| -> Value {
        let out = cake_bin()
            .current_dir(p)
            .args([
                "serve",
                "pr",
                "--wip",
                "wip",
                "--plan",
                "plan.toml",
                "--github-repo",
                "o/r",
                "--dry-run",
                "--json",
            ])
            .args(extra)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let first = serve(&[]);
    let requests: Vec<_> = first["requests"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| cake_gh::Request {
            method: r["method"].as_str().unwrap().into(),
            path: r["path"].as_str().unwrap().into(),
            body: r["body"].clone(),
            slice: r["slice"].as_str().map(str::to_string),
        })
        .collect();
    let mut hub = cake_gh::Fake::default();
    let first_edit = requests.iter().position(|r| r.method == "PATCH").unwrap();
    let made = hub.run(&requests[..first_edit]).unwrap();
    assert_eq!(made.len(), 3);
    let before = hub.prs().to_vec();
    assert_eq!(before.len(), 3);
    let expected = [
        (
            "Stack: on `main`, under `cake/pr/2`.",
            "Stack: on `main`, under #2.",
        ),
        (
            "Stack: on `cake/pr/1`, under `cake/pr/3`.",
            "Stack: on #1, under #3.",
        ),
        ("Stack: on `cake/pr/2`.", "Stack: on #2."),
    ];
    let edits = &requests[first_edit..];
    assert_eq!(edits.len(), expected.len());
    for ((r, pr), (old, new)) in edits.iter().zip(&before).zip(expected) {
        assert_eq!(r.method, "PATCH");
        let path = cake_gh::substitute_path(&r.path, &made).unwrap();
        assert_eq!(path, format!("/repos/o/r/pulls/{}", pr.number));
        assert!(pr.body.contains(old), "{}", pr.body);
        let after = pr.body.replacen(old, new, 1);
        let mut body = r.body.clone();
        cake_gh::substitute(&mut body, &made).unwrap();
        assert_eq!(body, serde_json::json!({"body": after}));
        let (status, reply) = hub.handle(&r.method, &path, body).unwrap();
        assert_eq!(status, 200, "{reply}");
        assert_eq!(reply["body"].as_str(), Some(after.as_str()));
    }

    for (path, file) in [
        ("/repos/o/r/pulls?state=open", "open.json"),
        ("/repos/o/r/stacks", "stacks.json"),
    ] {
        let (status, value) = hub.handle("GET", path, Value::Null).unwrap();
        assert_eq!(status, 200, "{value}");
        std::fs::write(p.join(file), value.to_string()).unwrap();
    }
    let again = serve(&["--update", "--open", "open.json", "--stacks", "stacks.json"]);
    assert_eq!(again["requests"], serde_json::json!([]), "{again}");
    assert_eq!(again["differences"], serde_json::json!([]), "{again}");
    let signed = serve(&[
        "--update", "--open", "open.json", "--stacks", "stacks.json", "--keep-stack-lines",
    ]);
    assert_eq!(signed["requests"], serde_json::json!([]), "{signed}");
}

#[test]
fn ice_check_fails_when_github_drifted_from_what_the_cake_derives() {
    let d = repo();
    let p = d.path();
    std::fs::write(p.join("plan.toml"), "[[slice]]\nid='pr/1'\nreviewers=[]\ntake=['a.txt']\n[[slice]]\nid='pr/2'\ntake=['shared.txt','new.txt']\n[fridge]\ntake=[]\n").unwrap();
    let cake = |a: &[&str]| {
        cake_bin()
            .current_dir(p)
            .args(a)
            .args(["--wip", "wip", "--plan", "plan.toml"])
            .output()
            .unwrap()
    };
    assert!(cake(&["ice"]).status.success());
    // serve the cake on a fakehub from the dry run's requests, then record what is open
    let dry = cake(&["serve", "pr", "--github-repo", "o/r", "--dry-run", "--json"]);
    let dry: serde_json::Value = serde_json::from_slice(&dry.stdout).unwrap();
    let reqs: Vec<cake_gh::Request> = dry["requests"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| cake_gh::Request {
            method: r["method"].as_str().unwrap().into(),
            path: r["path"].as_str().unwrap().into(),
            body: r["body"].clone(),
            slice: r["slice"].as_str().map(str::to_string),
        })
        .collect();
    let mut f = cake_gh::Fake::default();
    f.run(&reqs).unwrap();
    let record = |f: &mut cake_gh::Fake| {
        let (_, open) = f
            .handle(
                "GET",
                "/repos/o/r/pulls?state=open",
                serde_json::Value::Null,
            )
            .unwrap();
        let (_, stacks) = f
            .handle("GET", "/repos/o/r/stacks", serde_json::Value::Null)
            .unwrap();
        std::fs::write(p.join("open.json"), open.to_string()).unwrap();
        std::fs::write(p.join("stacks.json"), stacks.to_string()).unwrap();
    };
    record(&mut f);
    let check = |a: &[&str]| {
        cake(
            &[
                &[
                    "ice",
                    "--check",
                    "--github-repo",
                    "o/r",
                    "--open",
                    "open.json",
                    "--stacks",
                    "stacks.json",
                ][..],
                a,
            ]
            .concat(),
        )
    };
    let o = check(&[]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    // a reviewer asked by hand on GitHub is drift: the plan says nobody. (People a plan names wait
    // for passing checks, so only an empty list is held to before then.)
    f.handle(
        "POST",
        "/repos/o/r/pulls/1/requested_reviewers",
        serde_json::json!({"reviewers": ["octo"]}),
    )
    .unwrap();
    record(&mut f);
    let o = check(&["--json"]);
    assert!(!o.status.success());
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["drift"][0]["field"], "reviewers", "{v}");
    assert!(String::from_utf8_lossy(&o.stderr).contains("drifted"));
}

#[test]
fn a_slice_based_on_the_trunk_is_valid_and_independent() {
    use cake_core::lock::ice;
    let d = repo();
    let p = "[meta]\nbase='main'\n[[slice]]\nid='pr/1'\ntake=['a.txt']\n[[slice]]\nid='pr/2'\nbase='main'\ntake=['shared.txt','new.txt']\n[fridge]\ntake=[]\n";
    assert!(ice(d.path(), "main", "wip", p, &cut(p)).is_ok());
}

/// End to end on loopback: this test spawns the `fakehub` binary (built beside `cake`:
/// `cargo build -p cake-gh --features fake --bin fakehub`), runs `cake serve pr --github` against it
/// and asks fakehub what it holds. The child is killed when the test ends. Skips when fakehub is
/// not built. With CAKE_E2E_REPO/BASE/WIP/PLAN set it serves that cut instead of the fixture.
#[test]
fn serve_pr_against_a_spawned_fakehub() {
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;
    use std::time::Instant;
    struct Kill(std::process::Child);
    impl Drop for Kill {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let cake = Path::new(env!("CARGO_BIN_EXE_cake"));
    let fakehub = cake.with_file_name("fakehub");
    if !fakehub.is_file() {
        eprintln!("SKIPPED: {} is not built", fakehub.display());
        return;
    }
    let mut child = Command::new(&fakehub)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let _guard = Kill(child);
    let url = line
        .trim()
        .trim_start_matches("fakehub listening on ")
        .to_string();
    assert!(url.starts_with("http://127.0.0.1:"), "{line}");

    let fixture;
    let (repo_dir, base, wip, plan): (String, String, String, String) = match std::env::var(
        "CAKE_E2E_REPO",
    ) {
        Ok(r) => (
            r,
            std::env::var("CAKE_E2E_BASE").unwrap(),
            std::env::var("CAKE_E2E_WIP").unwrap(),
            std::env::var("CAKE_E2E_PLAN").unwrap(),
        ),
        Err(_) => {
            fixture = intended();
            let plan = fixture.path().join("plan.toml");
            std::fs::write(&plan, "[[slice]]\nid='pr/1'\ntake=['a.txt']\n[[slice]]\nid='pr/2'\ntake=['shared.txt','new.txt']\n[fridge]\ntake=[]\nnever=['.qual']\n").unwrap();
            (
                fixture.path().display().to_string(),
                "main".into(),
                "wip".into(),
                plan.display().to_string(),
            )
        }
    };
    let t = Instant::now();
    let o = Command::new(cake)
        .env("XDG_STATE_HOME", NO_STATE)
        .args([
            "serve", "pr", "--repo", &repo_dir, "--base", &base, "--wip", &wip, "--plan", &plan,
        ])
        .args(["--github-repo", "o/r", "--github", &url, "--json"])
        .current_dir(std::env::temp_dir())
        .output()
        .unwrap();
    let took = t.elapsed();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let served = v["served"].as_array().unwrap();
    eprintln!(
        "E2E served {} PRs in {took:?}: {}",
        served.len(),
        v["served"]
    );
    assert!(!served.is_empty());
    let (st, stacks) = fakehub_get(&url, "/repos/o/r/stacks");
    assert_eq!(st, 200);
    eprintln!("E2E fakehub stacks: {stacks}");
    let in_stacks: usize = stacks
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["pull_requests"].as_array().unwrap().len())
        .sum();
    assert!(in_stacks <= served.len());
}

/// GET against a loopback fakehub without any HTTP crate.
fn fakehub_get(url: &str, path: &str) -> (u16, serde_json::Value) {
    use std::io::{Read, Write};
    let addr = url.trim_start_matches("http://");
    let mut s = std::net::TcpStream::connect(addr).unwrap();
    write!(
        s,
        "GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut raw = String::new();
    s.read_to_string(&mut raw).unwrap();
    let status = raw.split_whitespace().nth(1).unwrap().parse().unwrap();
    let body = raw.split("\r\n\r\n").nth(1).unwrap_or("null");
    (
        status,
        serde_json::from_str(body).unwrap_or(serde_json::Value::Null),
    )
}

// ---- shelf life through the CLI -------------------------------------------------------------

const DAY: u64 = 24 * 3600;

fn shelf_cake(extra: &str) -> tempfile::TempDir {
    let d = repo();
    std::fs::write(
        d.path().join("plan.toml"),
        format!("[meta]\nbase='main'\n{extra}\n[[slice]]\nid='pr/1'\ntake=['a.txt']\n[[slice]]\nid='pr/2'\ntake=['shared.txt']\n[fridge]\ntake=['new.txt']\nwhy='waiting on review'\nsince='2026-08-01'\n"),
    )
    .unwrap();
    d
}

fn cake_at(d: &Path, verb: &[&str], now: u64) -> (bool, String, serde_json::Value) {
    let o = cake_bin()
        .current_dir(d)
        .args(verb)
        .args([
            "--repo",
            ".",
            "--wip",
            "wip",
            "--plan",
            "plan.toml",
            "--json",
            "--now",
            &now.to_string(),
        ])
        .output()
        .unwrap();
    let v = serde_json::from_slice(&o.stdout).unwrap_or(serde_json::Value::Null);
    (
        o.status.success(),
        String::from_utf8_lossy(&o.stderr).into_owned(),
        v,
    )
}

#[test]
fn ice_stamps_baked_times_and_re_icing_keeps_a_slices_age() {
    let d = shelf_cake("");
    let t0 = 1_800_000_000;
    assert!(cake_at(d.path(), &["ice"], t0).0);
    let lock = std::fs::read_to_string(d.path().join("cake.lock")).unwrap();
    assert_eq!(
        lock.matches(&format!("baked = {t0}")).count(),
        2,
        "two slices, not the fridge: {lock}"
    );
    // later, the plan gains a slice by splitting: pr/1 keeps its age, the new one starts now
    assert!(cake_at(d.path(), &["ice"], t0 + 9 * DAY).0);
    let lock2 = std::fs::read_to_string(d.path().join("cake.lock")).unwrap();
    assert_eq!(
        lock2.matches(&format!("baked = {t0}")).count(),
        2,
        "ages carried: {lock2}"
    );
    // --check does not care about baked times
    assert!(cake_at(d.path(), &["ice", "--check"], t0 + 99 * DAY).0);
}

#[test]
fn show_reports_fresh_and_stale_and_the_foryou_list_oldest_first() {
    let d = shelf_cake("");
    let t0 = 1_800_000_000;
    assert!(cake_at(d.path(), &["ice"], t0).0);
    let (ok, _, v) = cake_at(d.path(), &["show"], t0 + 2 * DAY);
    assert!(ok);
    assert_eq!(v["shelf"]["owners"][0]["state"], "fresh");
    assert_eq!(v["shelf"]["foryou"], serde_json::json!([]));
    let (_, _, v) = cake_at(d.path(), &["show"], t0 + 9 * DAY);
    assert_eq!(v["shelf"]["owners"][0]["state"], "stale");
    assert_eq!(v["shelf"]["owners"][0]["age_days"], 9);
    assert_eq!(
        v["shelf"]["foryou"][0]["choices"],
        serde_json::json!(["land", "fridge", "toss"])
    );
    // the plan's threshold overrides the default
    let d2 = shelf_cake("stale_after='30d'");
    assert!(cake_at(d2.path(), &["ice"], t0).0);
    let (_, _, v) = cake_at(d2.path(), &["show"], t0 + 9 * DAY);
    assert_eq!(v["shelf"]["owners"][0]["state"], "fresh");
}

#[test]
fn show_foryou_and_show_fridge_print_just_those() {
    let d = shelf_cake("");
    let t0 = 1_800_000_000;
    assert!(cake_at(d.path(), &["ice"], t0).0);
    let (ok, _, v) = cake_at(d.path(), &["show", "--foryou"], t0 + 10 * DAY);
    assert!(ok);
    let list = v["foryou"].as_array().unwrap();
    assert_eq!(list.len(), 2);
    assert!(list[0]["line"].as_str().unwrap().contains("10 days"));
    let (_, _, v) = cake_at(d.path(), &["show", "--fridge"], 1_792_800_000 + 100 * DAY);
    assert_eq!(v["fridge"]["why"], "waiting on review");
    // no record says why an entry is held, and `show --fridge` says so for each
    let entries = v["entries"].as_array().unwrap();
    assert_eq!(entries.len(), v["take"].as_array().unwrap().len());
    for e in entries {
        assert_eq!(e["problems"][0], "no record says why it is held", "{e}");
    }
    assert_eq!(
        v["fridge"]["review"]["still_want"], true,
        "filled 2026-08-01, now ~2027: more than 90 days"
    );
    let (_, _, v) = cake_at(d.path(), &["show", "--fridge"], parse_day("2026-08-15"));
    assert_eq!(v["fridge"]["review"]["still_want"], false);
}

fn parse_day(s: &str) -> u64 {
    cake_core::shelf::parse_date(s).unwrap()
}

// ---- toss, undo, new --from-pop --------------------------------------------------------------

const TOSS_PLAN: &str = "[[slice]]\nid='pr/1'\ntake=['a.txt']\n[[slice]]\nid='pr/2'\ntake=['shared.txt','new.txt']\n[fridge]\ntake=[]\n";

fn tree_of(d: &Path, rev: &str) -> String {
    let o = Command::new("git")
        .arg("-C")
        .arg(d)
        .args(["rev-parse", &format!("{rev}^{{tree}}")])
        .output()
        .unwrap();
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

#[test]
fn toss_is_a_dry_run_that_says_what_would_go_and_apply_removes_the_slice_and_undo_brings_it_back() {
    let d = repo();
    std::fs::write(d.path().join("plan.toml"), TOSS_PLAN).unwrap();
    let before = std::fs::read_to_string(d.path().join("plan.toml")).unwrap();
    let (ok, err, v) = cake_at(d.path(), &["toss", "pr/2"], 1_800_000_000);
    assert!(ok, "{err}");
    assert_eq!(v["applied"], false);
    assert_eq!(v["slice"], "pr/2");
    assert_eq!(
        v["hunks"].as_array().unwrap().len(),
        3,
        "two in shared.txt, one new file"
    );
    let wip_tree = tree_of(d.path(), "wip");
    assert_ne!(
        v["wip_tree_without"], wip_tree,
        "the wip without that slice is a different tree"
    );
    assert_eq!(
        std::fs::read_to_string(d.path().join("plan.toml")).unwrap(),
        before,
        "a dry run changes nothing"
    );
    assert!(!d.path().join("cake.oplog").exists());

    let (ok, err, v) = cake_at(d.path(), &["toss", "pr/2", "--apply"], 1_800_000_000);
    assert!(ok, "{err}");
    assert_eq!(v["applied"], true);
    let after = std::fs::read_to_string(d.path().join("plan.toml")).unwrap();
    assert!(!after.contains("pr/2") && after.contains("pr/1"), "{after}");
    let log = std::fs::read_to_string(d.path().join("cake.oplog")).unwrap();
    assert_eq!(log.lines().count(), 1);
    assert!(log.contains("\"toss\"") && log.contains("pr/2"));

    let (ok, err, v) = cake_at(d.path(), &["undo"], 1_800_000_100);
    assert!(ok, "{err}");
    assert_eq!(v["undone"], "toss");
    let back = std::fs::read_to_string(d.path().join("plan.toml")).unwrap();
    assert!(
        back.contains("pr/2") && back.contains("shared.txt"),
        "{back}"
    );
    assert!(
        cake_at(d.path(), &["ice"], 1_800_000_200).0,
        "the restored cake is iced again"
    );
    // nothing left to undo after the last op is undone
    assert!(!cake_at(d.path(), &["undo"], 1_800_000_300).0);
}

#[test]
fn toss_refuses_an_unknown_slice_and_a_slice_others_are_based_on_and_never_the_fridge_unnamed() {
    let d = repo();
    let plan = "[[slice]]\nid='pr/1'\ntake=['a.txt']\n[[slice]]\nid='pr/2'\nbase='pr/1'\ntake=['shared.txt']\n[fridge]\ntake=['new.txt']\n";
    std::fs::write(d.path().join("plan.toml"), plan).unwrap();
    let (ok, err, _) = cake_at(d.path(), &["toss", "pr/9", "--apply"], 1);
    assert!(!ok && err.contains("pr/9"), "{err}");
    let (ok, err, _) = cake_at(d.path(), &["toss", "pr/1", "--apply"], 1);
    assert!(
        !ok && err.contains("pr/2") && err.contains("based on"),
        "{err}"
    );
    assert_eq!(
        std::fs::read_to_string(d.path().join("plan.toml")).unwrap(),
        plan,
        "refused: unchanged"
    );
    // the fridge only when named
    let (ok, err, v) = cake_at(d.path(), &["toss", "fridge"], 1);
    assert!(ok, "{err}");
    assert_eq!(v["slice"], "fridge");
    assert_eq!(v["hunks"].as_array().unwrap().len(), 1);
}

#[test]
fn toss_refuses_a_slice_the_next_one_stands_on_without_naming_it() {
    // pr/2 has no `base`: it stands on pr/1 (the slice before it), as if it said base = 'pr/1'
    let d = repo();
    std::fs::write(d.path().join("plan.toml"), TOSS_PLAN).unwrap();
    let (ok, err, _) = cake_at(d.path(), &["toss", "pr/1", "--apply"], 1);
    assert!(
        !ok && err.contains("pr/2") && err.contains("based on"),
        "{err}"
    );
    assert_eq!(
        std::fs::read_to_string(d.path().join("plan.toml")).unwrap(),
        TOSS_PLAN,
        "refused: unchanged"
    );
    assert!(!d.path().join("cake.oplog").exists());
}

fn pop_repo() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    git(p, &["init", "-q", "-b", "main"]);
    git(p, &["config", "user.email", "t@t"]);
    git(p, &["config", "user.name", "t"]);
    std::fs::create_dir_all(p.join("src")).unwrap();
    std::fs::write(p.join("Cargo.toml"), "[package]\nname='x'\n").unwrap();
    std::fs::write(p.join("src/lib.rs"), "fn a() {}\n").unwrap();
    std::fs::write(
        p.join(".cake-pop.toml"),
        "stand = \"main\"\nstick = [\"Cargo.toml\"]\n",
    )
    .unwrap();
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "stand"]);
    git(p, &["checkout", "-q", "-b", "work"]);
    std::fs::write(p.join("src/lib.rs"), "fn a() {}\nfn b() {}\n").unwrap();
    std::fs::write(p.join("src/new.rs"), "fn n() {}\n").unwrap();
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "pop work"]);
    d
}

#[test]
fn new_from_pop_drafts_a_plan_for_the_pops_work_on_its_own_stand() {
    let pop = pop_repo();
    let out = tempfile::tempdir().unwrap();
    let plan_path = out.path().join("plan.toml");
    let o = cake_bin()
        .args([
            "new",
            "--from-pop",
            pop.path().to_str().unwrap(),
            "--wip",
            "work",
            "--out",
            plan_path.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["stand"], "main");
    assert_eq!(v["hunks"], 2);
    let plan = std::fs::read_to_string(&plan_path).unwrap();
    assert!(
        plan.contains("base = \"main\""),
        "its own stand is the base: {plan}"
    );
    assert!(plan.contains("src/**"), "{plan}");
    // and the drafted plan is iced as written
    let o = cake_bin()
        .current_dir(out.path())
        .args([
            "ice",
            "--repo",
            pop.path().to_str().unwrap(),
            "--wip",
            "work",
            "--plan",
            plan_path.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
}

/// A pop of an Empathic repository (origin on github.com/empathic) drafts as `cake plan` does
/// there: `[meta] repo` names it, no slice names its Nix, and the plan ices with the Nix in the
/// fridge.
#[test]
fn new_from_pop_of_an_empathic_repository_keeps_nix_in_the_fridge() {
    let pop = pop_repo();
    let p = pop.path();
    git(p, &["remote", "add", "origin", "https://github.com/empathic/clax.git"]);
    std::fs::create_dir_all(p.join("src/pkg")).unwrap();
    std::fs::write(p.join("flake.nix"), "{ }\n").unwrap();
    std::fs::write(p.join("src/pkg/default.nix"), "{ }\n").unwrap();
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "pop nix"]);
    let out = tempfile::tempdir().unwrap();
    let plan_path = out.path().join("plan.toml");
    let o = cake_bin()
        .args(["new", "--from-pop", p.to_str().unwrap(), "--wip", "work"])
        .args(["--out", plan_path.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let plan = std::fs::read_to_string(&plan_path).unwrap();
    assert!(plan.contains("repo = \"empathic/clax\""), "{plan}");
    assert!(plan.contains("base = \"main\""), "{plan}");
    assert!(!plan.contains(".nix"), "{plan}");
    assert!(plan.contains("src/**"), "{plan}");
    let c = cut(&plan);
    let us = units(p, "main", "work").unwrap();
    let owners = cake_core::plan::show(&us, &c).unwrap();
    let mut fridge: Vec<&str> = owners
        .iter()
        .filter(|o| o.owner == "fridge")
        .flat_map(|o| o.hunks.iter().map(|h| h.path.as_str()))
        .collect();
    fridge.sort();
    assert_eq!(fridge, ["flake.nix", "src/pkg/default.nix"], "{plan}");
    let o = cake_bin()
        .current_dir(out.path())
        .args(["ice", "--repo", p.to_str().unwrap(), "--wip", "work"])
        .args(["--plan", plan_path.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
}

#[test]
fn a_pop_that_edited_a_stick_file_does_not_graduate() {
    let pop = pop_repo();
    let p = pop.path();
    std::fs::write(p.join("Cargo.toml"), "[package]\nname='changed'\n").unwrap();
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "touched the stick"]);
    let out = tempfile::tempdir().unwrap();
    let o = cake_bin()
        .args([
            "new",
            "--from-pop",
            p.to_str().unwrap(),
            "--wip",
            "work",
            "--out",
            out.path().join("plan.toml").to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!o.status.success());
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("Cargo.toml") && err.contains("stick"), "{err}");
    assert!(!out.path().join("plan.toml").exists());
}

/// An insert-only `-U0` hunk carries no context, so `git apply` places it by the `+` line number,
/// which is wip's numbering. A slice that takes a later hunk of a file without the earlier ones
/// must still land it after the same base line.
#[test]
fn a_later_insert_hunk_taken_alone_lands_at_its_base_line() {
    use cake_core::tree::slice;
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    git(p, &["init", "-q", "-b", "main"]);
    git(p, &["config", "user.email", "t@t"]);
    git(p, &["config", "user.name", "t"]);
    let lines = |v: &[&str]| v.iter().map(|l| format!("{l}\n")).collect::<String>();
    let base: Vec<String> = (1..=10).map(|i| i.to_string()).collect();
    let base: Vec<&str> = base.iter().map(String::as_str).collect();
    std::fs::write(p.join("f"), lines(&base)).unwrap();
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "base"]);
    git(p, &["checkout", "-q", "-b", "wip"]);
    let wip = [
        "1", "2", "A1", "A2", "3", "4", "5", "6", "7", "8", "B", "9", "10",
    ];
    std::fs::write(p.join("f"), lines(&wip)).unwrap();
    git(p, &["commit", "-qam", "wip"]);
    let us = units(p, "main", "wip").unwrap();
    assert_eq!(us.len(), 2);
    let c = cut(&format!(
        "[[slice]]\nid = \"pr/b\"\ntake = [\"f#{}\"]\n[fridge]\ntake = [\"f\"]\n",
        us[1].id
    ));
    let out = tempfile::tempdir().unwrap();
    let made = slice(p, "main", "wip", &c, out.path()).unwrap();
    let shown = Command::new("git")
        .arg("-C")
        .arg(p)
        .args(["show", &format!("{}:f", made[0].1)])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&shown.stdout),
        lines(&["1", "2", "3", "4", "5", "6", "7", "8", "B", "9", "10"])
    );
    tree_check(p, "main", "wip", &c).unwrap();
}

/// Do hunk ids survive edits to the wip after a plan is written? A hunk's id is a hash of its own
/// changed lines (not its context or its position), so: editing elsewhere in the same file, even
/// shifting the hunk down, keeps the id and the plan still cuts the wip; editing the hunk's own
/// lines gives it a new id, and the plan's selector is then named as vanished (ice fails loudly,
/// it never silently re-assigns the hunk).
#[test]
fn hunk_ids_survive_edits_elsewhere_and_a_rewritten_hunk_is_named() {
    let d = repo();
    let p = d.path();
    let us = units(p, "main", "wip").unwrap();
    let id_of = |us: &[cake_core::diff::Unit], line: &str| {
        us.iter()
            .find(|u| u.path == "shared.txt" && u.body.contains(line))
            .map(|u| u.id.clone())
            .unwrap()
    };
    let (s2, s18) = (id_of(&us, "S2"), id_of(&us, "S18"));
    let c = cut(&format!(
        "[[slice]]\nid='pr/1'\ntake=['a.txt','shared.txt#{s2}']\n[[slice]]\nid='pr/2'\ntake=['shared.txt#{s18}','new.txt']\n[fridge]\ntake=[]\n"
    ));
    tree_check(p, "main", "wip", &c).unwrap();
    // the author edits the wip again: three lines inserted above S18 (which moves down), and a
    // new hunk elsewhere in the file that the plan does not name yet
    let s: String = (1..=20)
        .map(|i| match i {
            2 => "S2\n".into(),
            10 => "s10\nX1\nX2\nX3\n".into(),
            18 => "S18\n".into(),
            _ => format!("s{i}\n"),
        })
        .collect();
    std::fs::write(p.join("shared.txt"), s).unwrap();
    git(p, &["commit", "-qam", "wip, edited"]);
    let us = units(p, "main", "wip").unwrap();
    assert_eq!(id_of(&us, "S2"), s2, "a hunk above the edit keeps its id");
    assert_eq!(
        id_of(&us, "S18"),
        s18,
        "a hunk the edit shifted keeps its id"
    );
    // the plan still resolves those two; only the new hunk is unclaimed
    let probs = resolve(&us, &c).unwrap_err();
    assert_eq!(probs.len(), 1, "{probs:?}");
    assert!(matches!(&probs[0], Problem::Unassigned { .. }), "{probs:?}");
    // the author rewrites S18 itself: its id changes, and the plan names the selector as vanished
    let s: String = (1..=20)
        .map(|i| match i {
            2 => "S2\n".into(),
            18 => "S18, rewritten\n".into(),
            _ => format!("s{i}\n"),
        })
        .collect();
    std::fs::write(p.join("shared.txt"), s).unwrap();
    git(p, &["commit", "-qam", "wip, S18 rewritten"]);
    let us = units(p, "main", "wip").unwrap();
    assert_eq!(id_of(&us, "S2"), s2);
    assert_ne!(id_of(&us, "S18"), s18);
    let probs = resolve(&us, &c).unwrap_err();
    assert!(
        probs
            .iter()
            .any(|x| matches!(x, Problem::VanishedHunk { .. })),
        "{probs:?}"
    );
}

/// `cake list --query Q` runs the hunk query (jj-verbs) over base..wip through the real binary.
#[test]
fn list_query_picks_hunks_with_the_hunk_query_language() {
    let d = repo();
    let list = |q: &str, json: bool| {
        let mut c = cake_bin();
        c.current_dir(d.path())
            .args(["list", "--base", "main", "--wip", "wip", "--query", q]);
        if json {
            c.arg("--json");
        }
        c.output().unwrap()
    };
    // by path: a.txt has exactly one hunk (line 5 became A5)
    let o = list("changed(path:\"a.txt\")", false);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let text = String::from_utf8_lossy(&o.stdout).to_string();
    assert_eq!(text.lines().count(), 1, "{text}");
    let cols: Vec<&str> = text.trim_end().split('\t').collect();
    assert_eq!(cols[0], "a.txt");
    assert!(cols[1].starts_with("hunk-"), "{text}");
    assert_eq!(cols[2], "+A5");
    // by content: only the hunk whose changed text has S18
    let o = list("changed(content:\"S18\")", true);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let v = v.as_array().unwrap();
    assert_eq!(v.len(), 1, "{v:?}");
    assert_eq!(v[0]["path"], "shared.txt");
    assert_eq!(v[0]["added"], "S18\n");
    // the same hunk twice by id: the id is stable and selects it back
    let id = v[0]["lines_id"].as_str().unwrap().to_string();
    let o = list(&format!("lines(\"{id}\")"), true);
    let w: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(w.as_array().unwrap().len(), 1, "{w:?}");
    // set algebra: everything in shared.txt except the S18 hunk is the S2 hunk
    let o = list(
        "changed(path:\"shared.txt\") ~ changed(content:\"S18\")",
        true,
    );
    let w: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let w = w.as_array().unwrap();
    assert_eq!(w.len(), 1, "{w:?}");
    assert_eq!(w[0]["added"], "S2\n");
    // a query that does not parse is an error naming it, and the plain list is unchanged
    let o = list("nonsense(", false);
    assert!(!o.status.success());
    let o = cake_bin()
        .current_dir(d.path())
        .args(["list", "--base", "main", "--wip", "wip"])
        .output()
        .unwrap();
    assert!(o.status.success());
    assert!(String::from_utf8_lossy(&o.stdout).contains("a.txt#"));
}

/// `cake list` diffs against the plan's `[meta] base`, as show, move and ice do, so its hunk ids
/// are the plan's; `--base` still wins.
#[test]
fn list_diffs_against_the_plans_base() {
    let d = repo();
    let p = d.path();
    // mid: main plus new.txt, so against mid the wip has no new.txt hunk
    git(p, &["checkout", "-q", "-b", "mid", "main"]);
    std::fs::write(p.join("new.txt"), "n\n").unwrap();
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "mid"]);
    git(p, &["checkout", "-q", "wip"]);
    std::fs::write(
        p.join("plan.toml"),
        "[meta]\nbase = \"mid\"\n\n[fridge]\ntake = []\n",
    )
    .unwrap();
    let paths = |v: &serde_json::Value| -> Vec<String> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|h| h["path"].as_str().unwrap().to_string())
            .collect()
    };
    let (ok, v) = cake_json(p, &["list"]);
    assert!(ok, "{v}");
    assert!(!paths(&v).contains(&"new.txt".to_string()), "{v}");
    assert!(paths(&v).contains(&"a.txt".to_string()), "{v}");
    let (ok, v) = cake_json(p, &["list", "--base", "main"]);
    assert!(ok, "{v}");
    assert!(paths(&v).contains(&"new.txt".to_string()), "{v}");
}

/// `cake serve pr` sends a branch GitHub has as the PR base (never `origin/main`), and refuses a
/// slice that has no changes.
#[test]
fn serve_sends_a_branch_as_the_base_and_refuses_an_empty_slice() {
    let d = repo();
    let p = d.path();
    git(p, &["update-ref", "refs/remotes/origin/main", "main"]);
    let cake = |a: &[&str]| {
        cake_bin()
            .current_dir(p)
            .args(a)
            .output()
            .unwrap()
    };
    let serve = |plan: &str| {
        cake(&[
            "serve",
            "pr",
            "--github-repo",
            "o/r",
            "--dry-run",
            "--json",
            "--plan",
            plan,
            "--wip",
            "wip",
        ])
    };

    // plan --base origin/main names the branch GitHub has
    let o = cake(&["plan", "--base", "origin/main", "--wip", "wip"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let text = String::from_utf8_lossy(&o.stdout).to_string();
    assert!(text.contains("base = \"origin/main\"\ntrunk = \"main\"\n"), "{text}");
    std::fs::write(p.join("plan.toml"), &text).unwrap();
    let o = serve("plan.toml");
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let posts: Vec<&serde_json::Value> = v["requests"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["method"] == "POST" && r["path"] == "/repos/o/r/pulls")
        .collect();
    assert!(!posts.is_empty());
    for r in posts {
        assert_eq!(r["body"]["base"], "main", "{r}");
    }

    // a plan that still names the remote-tracking ref as its base is refused, saying what to set
    let bad = text.replace("trunk = \"main\"\n", "");
    std::fs::write(p.join("bad.toml"), &bad).unwrap();
    let o = serve("bad.toml");
    assert!(!o.status.success());
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("remote-tracking ref") && err.contains("trunk = \"main\""), "{err}");

    // a slice that claims nothing has no PR: refused by name, nothing printed as a request
    let empty = format!(
        "{text}\n[[slice]]\nid = \"pr/nothing\"\nbase = \"origin/main\"\ntake = [\"nothing/**\"]\n"
    )
    .replace("[fridge]\ntake = []\n", "")
    + "\n[fridge]\ntake = []\n";
    std::fs::write(p.join("empty.toml"), &empty).unwrap();
    let o = serve("empty.toml");
    assert!(!o.status.success(), "{}", String::from_utf8_lossy(&o.stdout));
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("no PR for a slice with no changes") && err.contains("pr/nothing"), "{err}");
}

/// `cake fetch` and `cake status` read GitHub only through gh (CAKE_GH), only with GETs, and only
/// for the plan's slice branches.
#[test]
fn fetch_and_status_read_through_gh_with_gets_for_the_plans_branches_only() {
    let d = repo();
    let p = d.path();
    std::fs::write(
        p.join("plan.toml"),
        "[[slice]]\nid='pr/1'\ntake=['a.txt','shared.txt','new.txt']\n[fridge]\ntake=[]\n",
    )
    .unwrap();
    // a stand-in gh: nothing is open (every list is empty); each call is logged
    let gh = p.join("gh-reads");
    let log = p.join("gh-reads.log");
    std::fs::write(
        &gh,
        format!(
            "#!/bin/sh\ncat > /dev/null\necho \"$*\" >> {}\nprintf 'HTTP/2.0 200 OK\\n\\n[]'\n",
            log.display()
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let cake = |a: &[&str]| {
        cake_bin()
            .current_dir(p)
            .env("CAKE_GH", &gh)
            .args(a)
            .args(["--plan", "plan.toml", "--github-repo", "o/r"])
            .output()
            .unwrap()
    };
    let o = cake(&["fetch", "--out", "pulls.json", "--stacks", "stacks.json"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let pulls: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(p.join("pulls.json")).unwrap()).unwrap();
    assert_eq!(pulls, serde_json::json!([]));
    assert_eq!(
        std::fs::read_to_string(p.join("stacks.json"))
            .unwrap()
            .trim(),
        "[]"
    );
    let o = cake(&["status"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(String::from_utf8_lossy(&o.stdout).contains("pr/1: no open PR"));
    let o = cake(&["status", "--json"]);
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["slices"][0]["state"], "none");
    assert_eq!(v["phases"][0]["phase"]["state"], "no-pr");
    // every call was a GET of a pulls list for the slice's own head branch
    let calls = std::fs::read_to_string(&log).unwrap();
    assert!(
        calls
            .lines()
            .all(|l| l.starts_with("api -X GET repos/o/r/pulls?head=o%3A")),
        "{calls}"
    );
}

/// `cake select <name>` prints a named selector's spans and each changed line it owns (text and
/// JSON); an empty selection is red, not an error. `cake ice` names each selection and writes its
/// resolution into cake.lock; a second run with nothing changed reuses it, and an edited selector
/// makes `ice --check` fail.
#[test]
fn cake_select_prints_a_selection_and_ice_records_and_reuses_it() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    let g = |a: &[&str]| git(p, &[&["-c", "commit.gpgsign=false"][..], a].concat());
    g(&["init", "-q", "-b", "main"]);
    g(&["config", "user.email", "t@t"]);
    g(&["config", "user.name", "t"]);
    std::fs::create_dir_all(p.join("src")).unwrap();
    let lib =
        "pub fn keep() -> u32 {\n    1\n}\n\npub fn retry_budget(n: u32) -> u32 {\n    n * 2\n}\n";
    std::fs::write(p.join("src/lib.rs"), lib).unwrap();
    g(&["add", "-A"]);
    g(&["commit", "-qm", "base"]);
    g(&["checkout", "-q", "-b", "wip"]);
    let lib = lib
        .replace("    1\n", "    10\n")
        .replace("n * 2", "n.min(5)");
    std::fs::write(p.join("src/lib.rs"), lib).unwrap();
    g(&["commit", "-qam", "wip"]);
    // selector files are read from the checkout, beside the plan
    std::fs::create_dir_all(p.join("cake/selectors")).unwrap();
    let record = "ab".repeat(32);
    let sel = |name: &str, item: &str| {
        format!(
            "name = \"{name}\"\nrecord = \"{record}\"\n\n[[find]]\nengine = \"tree-sitter\"\nlang = \"rust\"\nquery = '''(function_item name: (identifier) @n (#eq? @n \"{item}\")) @item'''\n"
        )
    };
    std::fs::write(
        p.join("cake/selectors/retry.toml"),
        sel("retry", "retry_budget"),
    )
    .unwrap();
    std::fs::write(
        p.join("cake/selectors/later.toml"),
        sel("later", "not_written_yet"),
    )
    .unwrap();
    std::fs::write(
        p.join("plan.toml"),
        "[[slice]]\nid = \"s1\"\nselects = [\"retry\", \"later\"]\n\n[[slice]]\nid = \"s2\"\ntake = [\"src/**\"]\n\n[fridge]\ntake = []\n",
    )
    .unwrap();
    let cake = |a: &[&str]| {
        let o = cake_bin()
            .current_dir(p)
            .args(a)
            .args(["--repo", ".", "--wip", "wip", "--plan", "plan.toml"])
            .output()
            .unwrap();
        (
            o.status.success(),
            String::from_utf8_lossy(&o.stdout).into_owned(),
            String::from_utf8_lossy(&o.stderr).into_owned(),
        )
    };

    let (ok, out, err) = cake(&["select", "retry"]);
    assert!(ok, "{err}");
    let got: Vec<&str> = out.lines().collect();
    assert_eq!(
        got,
        [
            "retry: 2 changed lines in 2 spans; record abababababab, side both, resolved",
            "span src/lib.rs:-5-7",
            "span src/lib.rs:+5-7",
            "src/lib.rs:-6\t    n * 2",
            "src/lib.rs:+6\t    n.min(5)",
        ]
    );
    // nothing found yet: red, shown, and not an error
    let (ok, out, err) = cake(&["select", "later"]);
    assert!(ok, "{err}");
    assert!(out.starts_with("later: empty"), "{out}");
    assert_eq!(out.lines().count(), 1, "{out}");
    let (ok, out, _) = cake(&["select", "retry", "--json"]);
    assert!(ok);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["name"], "retry");
    assert_eq!(v["empty"], false);
    assert_eq!(v["cached"], false);
    assert_eq!(
        v["spans"],
        serde_json::json!(["src/lib.rs:-5-7", "src/lib.rs:+5-7"])
    );
    assert_eq!(
        v["lines"],
        serde_json::json!(["src/lib.rs:-6", "src/lib.rs:+6"])
    );
    assert_eq!(
        v["atoms"][1],
        serde_json::json!({"line": "src/lib.rs:+6", "text": "    n.min(5)"})
    );
    assert_eq!(v["resolution"]["lines"], 2);
    let (ok, _, err) = cake(&["select", "nope"]);
    assert!(!ok && err.contains("nope.toml"), "{err}");

    let (ok, out, err) = cake(&["ice"]);
    assert!(ok, "{err}");
    assert!(out.contains("selector later: empty"), "{out}");
    assert!(
        out.contains("selector retry: 2 changed lines in 2 spans; resolved"),
        "{out}"
    );
    let lock = std::fs::read_to_string(p.join("cake.lock")).unwrap();
    assert!(
        lock.contains("[[selectors]]") && lock.contains("name = \"retry\""),
        "{lock}"
    );
    // nothing changed: the lock's resolutions are reused
    let (ok, out, err) = cake(&["ice"]);
    assert!(ok, "{err}");
    assert!(
        out.contains("selector retry: 2 changed lines in 2 spans; lock record reused"),
        "{out}"
    );
    assert_eq!(std::fs::read_to_string(p.join("cake.lock")).unwrap(), lock);
    let (ok, out, _) = cake(&["select", "retry"]);
    assert!(
        ok && out.lines().next().unwrap().ends_with("lock record reused"),
        "{out}"
    );
    let (ok, _, err) = cake(&["ice", "--check"]);
    assert!(ok, "{err}");
    // an edited selector re-resolves, and the lock no longer matches
    std::fs::write(p.join("cake/selectors/retry.toml"), sel("retry", "keep")).unwrap();
    let (ok, _, err) = cake(&["ice", "--check"]);
    assert!(!ok && err.contains("selector retry"), "{err}");
}

/// The pressure (docs/selectors.md, "## Pressure"): `cake ice` prints the table against the lock
/// on disk, `cake show` a section per slice (text and JSON); only overlap refuses `ice`, and a plan
/// that selects nothing prints none.
#[test]
fn cake_ice_and_show_print_the_pressure() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    let g = |a: &[&str]| git(p, &[&["-c", "commit.gpgsign=false"][..], a].concat());
    g(&["init", "-q", "-b", "main"]);
    g(&["config", "user.email", "t@t"]);
    g(&["config", "user.name", "t"]);
    std::fs::create_dir_all(p.join("src")).unwrap();
    let lib =
        "pub fn keep() -> u32 {\n    1\n}\n\npub fn retry_budget(n: u32) -> u32 {\n    n * 2\n}\n";
    std::fs::write(p.join("src/lib.rs"), lib).unwrap();
    g(&["add", "-A"]);
    g(&["commit", "-qm", "base"]);
    g(&["checkout", "-q", "-b", "wip"]);
    let lib = lib
        .replace("    1\n", "    10\n")
        .replace("n * 2", "n.min(5)");
    std::fs::write(p.join("src/lib.rs"), &lib).unwrap();
    // an intent record, so the slices' PR fields render
    std::fs::write(
        p.join(".qual"),
        intent("i1", "src/lib.rs", "Bound retries") + "\n",
    )
    .unwrap();
    g(&["add", ".qual"]);
    g(&["commit", "-qam", "wip"]);
    std::fs::create_dir_all(p.join("cake/selectors")).unwrap();
    let record = "ab".repeat(32);
    for (name, item) in [("retry", "retry_budget"), ("later", "not_written_yet")] {
        std::fs::write(
            p.join(format!("cake/selectors/{name}.toml")),
            format!(
                "name = \"{name}\"\nrecord = \"{record}\"\n\n[[find]]\nengine = \"tree-sitter\"\nlang = \"rust\"\nquery = '''(function_item name: (identifier) @n (#eq? @n \"{item}\")) @item'''\n"
            ),
        )
        .unwrap();
    }
    let plan = |s2_take: &str| {
        std::fs::write(
            p.join("plan.toml"),
            format!("[[slice]]\nid = \"s1\"\nselects = [\"retry\", \"later\"]\n\n[[slice]]\nid = \"s2\"\ntake = [{s2_take}]\n\n[fridge]\ntake = []\nnever = [\".qual\"]\n"),
        )
        .unwrap()
    };
    plan("\"src/**\"");
    let cake = |a: &[&str]| {
        let o = cake_bin()
            .current_dir(p)
            .args(a)
            .args(["--repo", ".", "--wip", "wip", "--plan", "plan.toml"])
            .output()
            .unwrap();
        (
            o.status.success(),
            String::from_utf8_lossy(&o.stdout).into_owned(),
            String::from_utf8_lossy(&o.stderr).into_owned(),
        )
    };
    let empty = "no changed line inside its 0 spans yet (red: work to do)";

    // no lock yet: `later` is red, `retry` a first resolution; both information
    let (ok, out, err) = cake(&["ice"]);
    assert!(ok, "{err}");
    assert!(
        out.contains(&format!("pressure\n  empty later in s1: {empty}\n  first retry in s1: 2 changed lines in 2 spans: src/lib.rs:-6 src/lib.rs:+6; the lock has no earlier resolution to compare with\niced: ")),
        "{out}"
    );
    // nothing changed since: only the red one is left
    let (ok, out, err) = cake(&["ice"]);
    assert!(ok, "{err}");
    assert!(
        out.contains(&format!("pressure\n  empty later in s1: {empty}\niced: ")),
        "{out}"
    );

    // retry_budget grows a line
    std::fs::write(
        p.join("src/lib.rs"),
        lib.replace("    n.min(5)\n", "    let _m = 5;\n    n.min(5)\n"),
    )
    .unwrap();
    g(&["commit", "-qam", "more"]);
    let grew = "grew retry: +1 changed line src/lib.rs:+6, in span src/lib.rs:+5-8";
    let (ok, out, err) = cake(&["show"]);
    assert!(ok, "{err}");
    assert!(
        out.contains(&format!(
            "pressure\n  s1\n    empty later: {empty}\n    {grew}\niced\n"
        )),
        "{out}"
    );
    let (ok, out, err) = cake(&["show", "--json"]);
    assert!(ok, "{err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["pressure"][0]["slice"], "s1");
    assert_eq!(v["pressure"][0]["rows"][1]["signal"], "grew");
    assert_eq!(
        v["pressure"][0]["rows"][1]["lines"],
        serde_json::json!(["src/lib.rs:+6"])
    );
    // the gate fails for the stale lock, and shows what moved
    let (ok, out, err) = cake(&["ice", "--check"]);
    assert!(!ok && err.contains("wip moved"), "{err}");
    assert!(out.contains("  grew retry in s1: +1 changed line"), "{out}");
    // the PR bodies are for people: the selectors and the pressure feed the inputs hash
    // (crates/cake-core/tests/pressure.rs), not the text
    let (ok, out, err) = cake(&["serve", "pr", "--github-repo", "o/r", "--dry-run", "--json"]);
    assert!(ok, "{err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    let bodies: Vec<&str> = v["requests"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["body"]["body"].as_str())
        .collect();
    assert!(!bodies.is_empty(), "{v}");
    for b in &bodies {
        // the one comment is cake's marker, last; GitHub hides it, and the rest is for people
        let b = b
            .strip_suffix(&format!("\n{}\n", cake_core::derive::MARKER))
            .unwrap_or_else(|| panic!("no marker last in:\n{b}"));
        assert!(b.starts_with("quality:"), "{b}");
        assert!(b.contains(" · record i1\n"), "{b}");
        assert!(b.contains("Touches `src/lib.rs`.\n"), "{b}");
        for no in ["retry", "later", "grew", "abababababab", "sha256", "<!--"] {
            assert!(!b.contains(no), "{no:?} in:\n{b}");
        }
    }
    let (ok, out, err) = cake(&["ice", "--json"]);
    assert!(ok, "{err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["iced"], true);
    assert_eq!(v["pressure"][1]["signal"], "grew");

    // a line of retry's that s2 also takes: overlap, and ice refuses
    plan("\"src/lib.rs:+6\", \"src/**\"");
    let (ok, out, err) = cake(&["ice"]);
    assert!(!ok, "{out}");
    assert!(
        out.contains("  overlap retry in s1: src/lib.rs:+6 also claimed by take in s2; ice refuses until one narrows\n"),
        "{out}"
    );
    assert!(err.contains("contested: src/lib.rs:+6 in src/lib.rs#"), "{err}");

    // a plan that selects nothing has no pressure
    std::fs::write(
        p.join("plan.toml"),
        "[[slice]]\nid = \"s1\"\ntake = [\"src/**\"]\n\n[fridge]\ntake = []\nnever = [\".qual\"]\n",
    )
    .unwrap();
    let (ok, out, err) = cake(&["ice"]);
    assert!(ok, "{err}");
    assert!(!out.contains("pressure"), "{out}");
}

#[test]
fn cake_red_commits_the_record_and_its_selector_onto_the_base_and_pushes_nothing() {
    use std::os::unix::fs::PermissionsExt;
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    let g = |a: &[&str]| git(p, &[&["-c", "commit.gpgsign=false"][..], a].concat());
    let read = |a: &[&str]| {
        let o = Command::new("git").arg("-C").arg(p).args(a).output().unwrap();
        assert!(o.status.success(), "{a:?}");
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    };
    g(&["init", "-q", "-b", "main"]);
    g(&["config", "user.email", "t@t"]);
    g(&["config", "user.name", "t"]);
    g(&["config", "commit.gpgsign", "false"]);
    std::fs::create_dir_all(p.join("src")).unwrap();
    let lib =
        "pub fn keep() -> u32 {\n    1\n}\n\npub fn retry_budget(n: u32) -> u32 {\n    n * 2\n}\n";
    std::fs::write(p.join("src/lib.rs"), lib).unwrap();
    g(&["add", "-A"]);
    g(&["commit", "-qm", "base"]);
    g(&["branch", "trunk"]);
    g(&["checkout", "-q", "-b", "wip"]);
    std::fs::write(p.join("src/lib.rs"), lib.replace("n * 2", "n.min(5)")).unwrap();
    g(&["commit", "-qam", "wip"]);
    let base = read(&["rev-parse", "main"]);

    // a stand-in for the qualifier CLI, first on PATH: it logs its arguments, appends a record to
    // the .qual beside the file and prints it
    let bin = tempfile::tempdir().unwrap();
    let log = bin.path().join("calls.log");
    let id = "c0ffee0123456789abcdef0123456789abcdef0123456789abcdef0123456789";
    let prog = bin.path().join("qualifier");
    std::fs::write(
        &prog,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\npath=${{3%%:*}}\nline='{{\"id\":\"{id}\"}}'\nprintf '%s\\n' \"$line\" >> \"$(dirname \"$path\")/.qual\"\nprintf '%s\\n' \"$line\"\n",
            log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&prog, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!(
        "{}:{}",
        bin.path().display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let cake = |a: &[&str]| {
        let o = cake_bin()
            .current_dir(p)
            .env("PATH", &path)
            .args(a)
            .args(["--repo", "."])
            .output()
            .unwrap();
        (
            o.status.success(),
            String::from_utf8_lossy(&o.stdout).into_owned(),
            String::from_utf8_lossy(&o.stderr).into_owned(),
        )
    };
    let calls = || {
        std::fs::read_to_string(&log)
            .map(|t| t.lines().map(str::to_string).collect::<Vec<_>>())
            .unwrap_or_default()
    };
    let worktrees = || {
        read(&["worktree", "list", "--porcelain"])
            .lines()
            .filter(|l| l.starts_with("worktree "))
            .count()
    };

    // three words, and --selector takes a name; a refusal runs no qualifier
    let usage = "usage: cake red <kind> <loc> <msg> [--selector <name>]";
    let (ok, _, err) = cake(&["red", "blocker", "src/lib.rs:6"]);
    assert!(!ok && err.contains(usage), "{err}");
    let (ok, _, err) = cake(&["red", "blocker", "src/lib.rs:6", "bounded", "--selector"]);
    assert!(!ok && err.contains("--selector takes a name"), "{err}");
    let (ok, _, err) = cake(&["red", "blocker", "src/lib.rs:6", "bounded", "--base", "wip"]);
    assert!(!ok && err.contains("has wip checked out"), "{err}");
    assert!(calls().is_empty());
    assert_eq!(read(&["rev-parse", "main"]), base);

    // the base defaults to main: one commit onto it, holding the .qual and the selector
    let (ok, out, err) = cake(&[
        "red",
        "blocker",
        "src/lib.rs:6",
        "retry budget is bounded",
        "--selector",
        "retry-bounded",
    ]);
    assert!(ok, "{err}");
    let now = read(&["rev-parse", "main"]);
    assert_eq!(
        out,
        format!(
            "recorded blocker at src/lib.rs:6 in a worktree of main: record c0ffee012345\n  src/.qual\n  cake/selectors/retry-bounded.toml: finds function_item retry_budget in src/lib.rs (lines 5-7 at the base); empty until the wip changes it (red)\ncommitted {} onto main (was {}); nothing pushed\n",
            &now[..12],
            &base[..12]
        )
    );
    assert_eq!(
        calls(),
        ["record blocker src/lib.rs:6 retry budget is bounded --format json"]
    );
    assert_eq!(read(&["rev-parse", "main~1"]), base);
    assert_eq!(
        read(&["diff", "--name-only", &base, "main"]),
        "cake/selectors/retry-bounded.toml\nsrc/.qual"
    );
    let toml = read(&["show", "main:cake/selectors/retry-bounded.toml"]);
    assert!(toml.contains(&format!("record = \"{id}\"")), "{toml}");
    assert!(toml.contains("(#eq? @name \"retry_budget\")) @item"), "{toml}");
    assert_eq!(read(&["rev-parse", "--abbrev-ref", "HEAD"]), "wip");
    assert_eq!(read(&["status", "--porcelain"]), "");
    assert_eq!(worktrees(), 1);

    // --base names another branch; --json is the same struct
    let (ok, out, err) = cake(&[
        "red",
        "guarantee",
        "src/lib.rs:1",
        "keep stays one",
        "--base",
        "trunk",
        "--json",
    ]);
    assert!(ok, "{err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["branch"], "trunk");
    assert_eq!(v["was"], base);
    assert_eq!(v["commit"], read(&["rev-parse", "trunk"]));
    assert_eq!(v["record"], id);
    assert_eq!(v["files"], serde_json::json!(["src/.qual"]));
    assert!(v["selector"].is_null(), "{v}");
    assert_eq!(read(&["rev-parse", "main"]), now);
    assert_eq!(calls().len(), 2);
    assert_eq!(worktrees(), 1);
}

/// A plan file in the tree (`cake/live/pr.toml`, `cake/slice/cut.toml`, `cake/slice/pr.toml`)
/// is a plan typed by hand: a verb that reads the plan refuses it, saying to delete it and write
/// quality quals and selectors, and never reads it.
#[test]
fn a_plan_file_in_the_tree_is_refused_and_never_read() {
    for path in ["cake/live/pr.toml", "cake/slice/cut.toml", "cake/slice/pr.toml"] {
        let d = intended();
        let p = d.path();
        let f = p.join(path);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(&f, LIVE_PLAN).unwrap();
        for verb in [&["ice"][..], &["show"], &["bake", "--json"]] {
            let o = cake_bin()
                .current_dir(p)
                .args(verb)
                .args(["--wip", "wip"])
                .output()
                .unwrap();
            assert!(!o.status.success(), "{path} {verb:?}");
            let err = String::from_utf8_lossy(&o.stderr);
            assert!(
                err.contains(&format!("{path}: plan files are gone"))
                    && err.contains("delete it")
                    && err.contains("quality quals")
                    && err.contains(".qualifier-names.json"),
                "{path} {verb:?}: {err}"
            );
        }
        assert!(!p.join("cake.lock").exists() && !p.join("cake/live/cake.lock").exists());
    }
}

/// `cake wip-on-base`: the one-commit rule for a check outside cake (the cut flake's
/// `checks.wip-on-base`): exit 0 for one commit on the base, exit 1 naming both commits otherwise.
#[test]
fn wip_on_base_passes_one_commit_and_refuses_two_naming_both() {
    let d = repo();
    let p = d.path();
    let run = |a: &[&str]| {
        let o = cake_bin().arg("wip-on-base").arg("--repo").arg(p).args(a).output().unwrap();
        (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
    };
    let (ok, out) = run(&["--wip", "wip", "--base", "main", "--exact"]);
    assert!(ok, "{out}");
    git(p, &["commit", "-q", "--allow-empty", "-m", "a second wip commit"]);
    let (ok, out) = run(&["--wip", "wip", "--base", "main"]);
    assert!(!ok, "{out}");
    let rev = |r: &str| {
        let o = Command::new("git").arg("-C").arg(p).args(["rev-parse", r]).output().unwrap();
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    };
    assert!(out.contains(&rev("wip")) && out.contains(&rev("main")), "{out}");
    assert!(out.contains("cake stand --flatten"), "{out}");
    let (ok, out) = run(&["--wip", "wip"]);
    assert!(!ok && out.contains("usage: cake wip-on-base"), "{out}");
}

/// With no plan file, the plan is derived from the wip's intent records and its names registry:
/// `cake plan --from-intents` writes one slice per quality, named by the intent's `quality:` tag, taking the hunks its names' selectors reach at the wip, with the unreached `.qual`
/// and registry in the fridge; and a verb that reads the plan (`show`, `ice`) runs on that derived
/// plan when no `--plan` is given and no plan file is there.
#[test]
fn with_no_plan_file_the_plan_is_derived_from_the_intent_records() {
    let d = repo();
    let p = d.path();
    let quote = |path: &str, exact: &str| serde_json::json!({"type": "quote", "path": path, "exact": exact});
    let reg = serde_json::json!({"q": {
        "a": {"$description": "the a change", "$value": [quote("a.txt", "A5")]},
        "shared": {"$description": "the shared changes",
            "$value": [quote("shared.txt", "S2"), quote("shared.txt", "S18")]},
        "new": {"$description": "the new file", "$value": [quote("new.txt", "n")]}
    }});
    std::fs::write(p.join(".qualifier-names.json"), reg.to_string()).unwrap();
    let tag = |rec: String, slug: &str| {
        rec.replace(r#""kind":"intent""#, &format!(r#""kind":"intent","tags":["quality:{slug}"]"#))
    };
    let q = [
        tag(intent("i1", "q.a", "A changes"), "changes"),
        tag(intent("i2", "q.shared", "Shared changes"), "shared-changes"),
        tag(intent("i3", "q.new", "New file"), "new-file"),
    ]
    .join("\n");
    std::fs::write(p.join(".qual"), q + "\n").unwrap();
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "intents"]);
    let run = |verb: &[&str]| {
        cake_bin()
            .current_dir(p)
            .args(verb)
            .args(["--repo", ".", "--wip", "wip"])
            .output()
            .unwrap()
    };
    let o = run(&["plan", "--from-intents", "--json"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let cut = cake_core::cut::Cut::parse(v["plan"].as_str().unwrap()).unwrap();
    let slices: Vec<(&str, Vec<String>)> = cut
        .slices
        .iter()
        .map(|s| (s.id.as_str(), s.take.clone()))
        .collect();
    assert_eq!(
        slices,
        [
            ("changes", vec![".qual:+1".to_string(), "a.txt".to_string()]),
            ("shared-changes", vec![".qual:+2".to_string(), "shared.txt".to_string()]),
            ("new-file", vec![".qual:+3".to_string(), "new.txt".to_string()]),
        ]
    );
    // each intent record goes with the quality its subject names; the registry is the fridge's
    assert_eq!(cut.fridge.take, [".qualifier-names.json"]);
    assert_eq!(v["report"]["slices"][1][1][0], "i2");
    assert!(
        v["report"]["regions"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!(["shared-changes", "q.shared", "shared.txt", 18, 18])),
        "{v}"
    );
    // Give the target its own registry, with a different place for q.a.
    let registries = tempfile::tempdir().unwrap();
    let owner = registries.path().join("test-owner");
    std::fs::create_dir(&owner).unwrap();
    let registry = owner.join("test-repo.jsonl");
    let mut target_registry = cake_core::names::to_jsonl(&reg.to_string()).unwrap();
    target_registry.push_str(
        "{\"name\":\"q.a\",\"supersedes\":\"q.a\",\"value\":[{\"type\":\"file\",\"path\":\"a.txt\"}]}\n",
    );
    std::fs::write(&registry, target_registry).unwrap();
    let o = cake_bin()
        .current_dir(p)
        .env("CAKE_NAMES_DIR", registries.path())
        .args(["plan", "--from-intents", "--json", "--wip", "wip"])
        .args(["--github-repo", "test-owner/test-repo"])
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let target: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let lines = std::fs::read_to_string(p.join("a.txt")).unwrap().lines().count();
    assert!(
        target["report"]["regions"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!(["changes", "q.a", "a.txt", 1, lines])),
        "{target}"
    );
    // no plan file anywhere: show and ice read the derived plan, and say so
    assert!(!p.join("cake/live/pr.toml").exists() && !p.join("cake/slice/cut.toml").exists());
    let o = run(&["show"]);
    let (out, err) = (
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr),
    );
    assert!(o.status.success(), "{err}");
    assert!(err.contains("no plan file: 3 slice(s) derived"), "{err}");
    assert!(
        out.contains("shared-changes") && out.contains("new-file"),
        "{out}"
    );
    let o = run(&["ice"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    // a verb that edits the plan still needs the file
    let o = run(&["toss", "changes"]);
    assert!(!o.status.success());
}

#[test]
fn derived_plan_reports_and_pins_rust_kind_matches() {
    let d = repo();
    let p = d.path();
    let registry = tempfile::tempdir().unwrap();
    let owner = registry.path().join("test-owner");
    std::fs::create_dir(&owner).unwrap();
    let file = owner.join("test-repo.jsonl");
    let contents = b"{\"name\":\"quality\",\"value\":[{\"kind\":\"fn\",\"name\":\"greet\"}]}\n";
    std::fs::write(&file, contents).unwrap();
    let record = intent("i1", "quality", "A user can greet").replace(
        r#""kind":"intent""#,
        r#""kind":"intent","tags":["quality:greet"]"#,
    );
    std::fs::write(p.join(".qual"), record + "\n").unwrap();
    let node = "fn greet() {}";
    std::fs::write(p.join("greet.rs"), format!("/// greet\n{node}\n")).unwrap();
    git(p, &["add", ".qual", "greet.rs"]);
    git(p, &["commit", "-qm", "Add a greeting"]);
    let o = cake_bin()
        .current_dir(p)
        .env("CAKE_NAMES_DIR", registry.path())
        .args(["plan", "--from-intents", "--json", "--wip", "wip"])
        .args(["--github-repo", "test-owner/test-repo"])
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let cut = Cut::parse(v["plan"].as_str().unwrap()).unwrap();
    let blob = Command::new("git")
        .current_dir(p)
        .args(["rev-parse", "wip:greet.rs"])
        .output()
        .unwrap();
    assert!(blob.status.success());
    let expected = serde_json::json!([{
        "name": "quality", "selector_index": 0, "file": "greet.rs",
        "start_line": 1, "end_line": 2,
        "blob_sha": String::from_utf8(blob.stdout).unwrap().trim(),
        "node_sha256": cake_core::pins::sha256(node),
    }]);
    assert_eq!(v["report"]["matches"], expected);
    assert_eq!(
        serde_json::to_value(&cut.matches["greet"]).unwrap(),
        expected
    );
    // the match spans the whole new file, so the slice takes it (cut from matches) and the fridge does not
    assert!(
        cut.slices
            .iter()
            .any(|s| s.take.iter().any(|take| take.starts_with("greet.rs"))),
        "{}",
        v["plan"]
    );
    assert!(!cut.fridge.take.iter().any(|take| take.starts_with("greet.rs")));
    assert_eq!(std::fs::read(&file).unwrap(), contents);
}
