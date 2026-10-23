use std::path::Path;
use std::process::Command;

use cake::cut::Cut;
use cake::diff::{hunk_id, parse};
use cake::resolve::{Problem, glob, resolve};
use cake::tree::{tree_check, units};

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
title = "one"
take = ["a.txt", "shared.txt#{first}"]
[[slice]]
id = "pr/2"
title = "two"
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
    let c = cut("[[slice]]\nid='pr/1'\ntitle='t'\ntake=['a.txt']\n[hold]\ntake=['new.txt']\n");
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
        "[[slice]]\nid='pr/1'\ntitle='t'\ntake=['a.txt','shared.txt','new.txt']\n[[slice]]\nid='pr/2'\ntitle='t'\ntake=['a.txt']\n[hold]\ntake=[]\n",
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
        "[[slice]]\nid='pr/1'\ntitle='t'\nbase='pr/9'\ntake=['a.txt','shared.txt','new.txt','a.txt#deadbeef0000']\n[hold]\ntake=[]\n",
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
        "[[slice]]\nid='pr/1'\ntitle='t'\ntake=['*.txt']\n[[slice]]\nid='pr/2'\ntitle='t'\ntake=['new.txt']\n[hold]\ntake=[]\n",
    );
    let owned = resolve(&us, &c).unwrap();
    assert_eq!(owned["pr/2"].len(), 1);
    assert_eq!(owned["pr/1"].len(), 3);
    tree_check(d.path(), "main", "wip", &c).unwrap();
}

#[test]
fn slice_writes_a_patch_and_tree_per_slice_and_the_stack_ends_at_wips_tree() {
    use cake::tree::slice;
    let d = repo();
    let c = cut(
        "[[slice]]\nid='pr/1'\ntitle='one'\ntake=['a.txt']\n[[slice]]\nid='pr/2'\ntitle='two'\ntake=['shared.txt']\n[box]\ntake=['new.txt']\nwhy='held'\n",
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
        "[[slice]]\nid='pr/1'\ntitle='t'\ntake=['crlf.txt']\n[box]\ntake=['a.txt','shared.txt','new.txt']\n",
    );
    tree_check(p, "main", "wip", &c).unwrap();
}

#[test]
fn jj_lib_ices_files_by_fileset_on_tree_ids() {
    use cake::jj::{FileProblem, Jj};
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

const PLAN: &str = "[[slice]]\nid='pr/1'\ntitle='t'\ntake=['a.txt','shared.txt']\n[fridge]\ntake=['new.txt']\nwhy='held'\n";

#[test]
fn the_fridge_table_is_named_fridge_and_the_old_box_and_hold_names_still_parse() {
    for name in ["fridge", "box", "hold"] {
        let c = cut(&format!(
            "[[slice]]\nid='a'\ntitle='t'\ntake=['x']\n[{name}]\ntake=['y']\n"
        ));
        assert_eq!(c.fridge.take, ["y"], "[{name}]");
    }
}

#[test]
fn ice_computes_a_lock_that_pins_plan_commits_and_every_step_tree() {
    use cake::lock::ice;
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
    let again = cake::lock::Lock::parse(&lock.to_toml()).unwrap();
    assert_eq!(again, lock);
}

#[test]
fn a_cake_with_an_unclaimed_hunk_is_not_iced_and_names_the_crumbs() {
    use cake::lock::ice;
    let d = repo();
    let p = "[[slice]]\nid='pr/1'\ntitle='t'\ntake=['a.txt']\n[box]\ntake=['new.txt']\n";
    let why = ice(d.path(), "main", "wip", p, &cut(p)).unwrap_err();
    assert!(!why.is_empty());
    assert!(why.iter().any(|w| w.contains("shared.txt")), "{why:?}");
}

#[test]
fn a_stale_lock_is_not_iced_with_the_reason() {
    use cake::lock::{ice, stale};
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
        Command::new(env!("CARGO_BIN_EXE_cake"))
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

fn cake_json(d: &Path, verb: &[&str]) -> (bool, serde_json::Value) {
    let o = Command::new(env!("CARGO_BIN_EXE_cake"))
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
    let p = "[[slice]]\nid='pr/1'\ntitle='t'\ntake=['a.txt']\n[fridge]\ntake=['new.txt']\n";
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

#[test]
fn plan_drafts_a_plan_that_is_iced_as_written() {
    use cake::{lock::ice, plan::draft};
    let d = repo();
    let us = units(d.path(), "main", "wip").unwrap();
    let text = draft(&us);
    let c = cut(&text);
    assert!(c.fridge.take.is_empty());
    assert!(ice(d.path(), "main", "wip", &text, &c).is_ok(), "{text}");
    // root files grouped, each path named
    assert!(text.contains("a.txt") && text.contains("new.txt"));
}

#[test]
fn move_sends_one_hunk_to_another_owner_and_the_cake_stays_iced() {
    use cake::{lock::ice, plan::move_hunk};
    let d = repo();
    let us = units(d.path(), "main", "wip").unwrap();
    let hunk = us.iter().find(|u| u.path == "shared.txt").unwrap();
    let sel = format!("shared.txt#{}", hunk.id);
    let plan = "[[slice]]\nid='pr/1'\ntitle='one'\ntake=['a.txt','shared.txt']\n[[slice]]\nid='pr/2'\ntitle='two'\ntake=['new.txt']\n[fridge]\ntake=[]\n";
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
    use cake::plan::show;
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
        Command::new(env!("CARGO_BIN_EXE_cake"))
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
    let mut c = Command::new(env!("CARGO_BIN_EXE_cake"))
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
    use cake::{diff::Unit, plan::draft};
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
