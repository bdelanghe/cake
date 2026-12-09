//! `cake watch` end to end, offline: a bare "origin" holding main and a wip branch, a stand-in gh
//! that answers from it, and real pushes.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

fn git(d: &Path, a: &[&str]) -> String {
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

fn script(path: &Path, body: &str) {
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

struct World {
    _d: tempfile::TempDir,
    work: PathBuf,
    origin: PathBuf,
    root: PathBuf,
    gh: PathBuf,
    log: PathBuf,
}

const PLAN: &str = "[meta]\nbase='main'\ntrunk='main'\nbranch='stack/{n}-{id}'\n[[slice]]\nid='one'\ntitle='one'\ntake=['a.txt']\n[[slice]]\nid='two'\ntitle='two'\ntake=['b.txt']\n[fridge]\ntake=[]\nnever=['.qual']\n";

/// The wip's `.qual`: an intent record on each slice's file, so both slices' PR fields render.
const QUAL: &str = r#"{"metabox":"1","type":"annotation","subject":"a.txt","issuer":"seat:t","created_at":"2026-12-02T00:00:00Z","id":"i1","body":{"kind":"intent","summary":"A grows"}}
{"metabox":"1","type":"annotation","subject":"b.txt","issuer":"seat:t","created_at":"2026-12-02T00:00:00Z","id":"i2","body":{"kind":"intent","summary":"B arrives"}}
"#;

fn world() -> World {
    world_on("main")
}

/// The world with its trunk branch called `trunk`.
fn world_on(trunk: &str) -> World {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().to_path_buf();
    let work = root.join("work");
    let origin = root.join("origin.git");
    std::fs::create_dir_all(&work).unwrap();
    git(&work, &["init", "-q", "-b", trunk]);
    git(&work, &["config", "user.email", "t@t"]);
    git(&work, &["config", "user.name", "t"]);
    std::fs::write(work.join("a.txt"), "a\n").unwrap();
    git(&work, &["add", "-A"]);
    git(&work, &["commit", "-qm", "base"]);
    git(&work, &["checkout", "-qb", "wip/x"]);
    std::fs::write(work.join("a.txt"), "a\nA\n").unwrap();
    std::fs::write(work.join("b.txt"), "b\n").unwrap();
    std::fs::write(work.join(".qual"), QUAL).unwrap();
    git(&work, &["add", "-A"]);
    git(&work, &["commit", "-qm", "wip: all"]);
    git(&root, &["init", "-q", "--bare", origin.to_str().unwrap()]);
    git(
        &work,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    git(&work, &["push", "-q", "origin", trunk, "wip/x"]);
    let log = root.join("calls.log");
    // gh: branches answer from origin (404 when absent); rules/pulls/stacks lists are empty;
    // a POST answers PR #7
    let gh = root.join("gh");
    script(
        &gh,
        &format!(
            "#!/bin/sh\necho \"gh $*\" >> '{log}'\ncat > /dev/null\ncase \"$*\" in\n\
             *rules/branches/*) printf 'HTTP/2.0 200 OK\\n\\n[]' ;;\n\
             *repos/o/r/branches/*) b=${{4#repos/o/r/branches/}}; b=${{b%% *}}\n\
               if c=$(git --git-dir='{origin}' rev-parse -q --verify \"refs/heads/$b\"); then t=$(git --git-dir='{origin}' rev-parse \"$c^{{tree}}\"); printf 'HTTP/2.0 200 OK\\n\\n{{\"commit\":{{\"sha\":\"%s\",\"commit\":{{\"tree\":{{\"sha\":\"%s\"}}}}}}}}' \"$c\" \"$t\"; else printf 'HTTP/2.0 404 Not Found\\n\\n{{}}'; fi ;;\n\
             *\\ repos/o/r\\ -i) if [ -e '{root}/no-default' ]; then printf 'HTTP/2.0 404 Not Found\\n\\n{{}}'; else printf 'HTTP/2.0 200 OK\\n\\n{{\"default_branch\":\"{trunk}\"}}'; fi ;;\n\
             *-X\\ GET*) printf 'HTTP/2.0 200 OK\\n\\n[]' ;;\n\
             *) printf 'HTTP/2.0 201 Created\\n\\n{{\"number\":7}}' ;;\n\
             esac\n",
            log = log.display(),
            origin = origin.display(),
            root = root.display()
        ),
    );
    World {
        _d: d,
        work,
        origin,
        root,
        gh,
        log,
    }
}

fn targets(w: &World, repo: &str, with_plan: bool) -> PathBuf {
    targets_with(w, repo, with_plan.then_some(PLAN))
}

fn targets_with(w: &World, repo: &str, plan: Option<&str>) -> PathBuf {
    let dir = w.root.join("cake-x");
    std::fs::create_dir_all(&dir).unwrap();
    if let Some(plan) = plan {
        std::fs::write(dir.join("plan.toml"), plan).unwrap();
    }
    let t = w.root.join("targets.toml");
    std::fs::write(
        &t,
        format!(
            "[[wip]]\nrepo = '{repo}'\nclone = '{}'\nbranch = 'wip/x'\ndir = '{}'\n",
            w.work.display(),
            dir.display()
        ),
    )
    .unwrap();
    t
}

fn watch(w: &World, t: &Path) -> serde_json::Value {
    let o = Command::new(env!("CARGO_BIN_EXE_cake"))
        .current_dir(&w.work)
        .env("CAKE_GH", &w.gh)
        .args(["watch", "--targets", t.to_str().unwrap(), "--state"])
        .arg(w.root.join("state"))
        .arg("--json")
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    serde_json::from_slice(&o.stdout).unwrap()
}

fn calls(w: &World) -> String {
    std::fs::read_to_string(&w.log).unwrap_or_default()
}

#[test]
fn a_moved_wip_is_baked_pushed_and_served_once() {
    let w = world();
    let t = targets(&w, "o/r", true);
    let v = watch(&w, &t);
    assert_eq!(v[0]["state"], "served", "{v}");
    let pushed = git(
        &w.origin,
        &["for-each-ref", "--format=%(refname)", "refs/heads/stack"],
    );
    assert_eq!(pushed, "refs/heads/stack/1-one\nrefs/heads/stack/2-two");
    // the top slice branch is the wip's tree without the records, which are never served: the same
    // mode and blob for every other path, and no `.qual` at all
    let listed = git(&w.origin, &["ls-tree", "-r", "wip/x"]);
    let served: Vec<&str> = listed.lines().filter(|l| !l.ends_with("\t.qual")).collect();
    assert_eq!(served.len() + 1, listed.lines().count(), "{listed}");
    assert_eq!(
        git(&w.origin, &["ls-tree", "-r", "stack/2-two"]),
        served.join("\n")
    );
    assert_eq!(
        calls(&w).matches("-X POST repos/o/r/pulls").count(),
        2,
        "{}",
        calls(&w)
    );
    // nothing moved: nothing is sent again
    let before = calls(&w).len();
    let v = watch(&w, &t);
    assert_eq!(v[0]["state"], "unchanged", "{v}");
    assert_eq!(calls(&w).len(), before);
}

/// A slice leaves the plan by hand, with no lock or state kept (a CI run starts like that): the one
/// after it, now first, is still pushed to its own branch, and no second branch appears.
#[test]
fn a_slice_whose_number_changes_keeps_its_branch() {
    let w = world();
    let t = targets(&w, "o/r", true);
    assert_eq!(watch(&w, &t)[0]["state"], "served");
    let first = git(&w.origin, &["rev-parse", "stack/2-two"]);
    let dir = w.root.join("cake-x");
    let two = PLAN[PLAN.find("[[slice]]\nid='two'").unwrap()..].replace("take=[]", "take=['a.txt']");
    let meta = &PLAN[..PLAN.find("[[slice]]").unwrap()];
    std::fs::write(dir.join("plan.toml"), format!("{meta}{two}")).unwrap();
    std::fs::remove_file(dir.join("cake.lock")).unwrap();
    std::fs::remove_dir_all(w.root.join("state")).unwrap();
    let v = watch(&w, &t);
    assert_eq!(v[0]["state"], "served", "{v}");
    assert_eq!(
        git(&w.origin, &["for-each-ref", "--format=%(refname)", "refs/heads/stack"]),
        "refs/heads/stack/1-one\nrefs/heads/stack/2-two"
    );
    assert_ne!(git(&w.origin, &["rev-parse", "stack/2-two"]), first);
}

#[test]
fn a_wip_the_plan_no_longer_cuts_sends_nothing() {
    let w = world();
    let t = targets(&w, "o/r", true);
    // the author adds a file no slice claims
    std::fs::write(w.work.join("c.txt"), "c\n").unwrap();
    git(&w.work, &["add", "-A"]);
    git(&w.work, &["commit", "-qm", "wip: more"]);
    git(&w.work, &["push", "-q", "origin", "wip/x"]);
    let v = watch(&w, &t);
    assert_eq!(v[0]["state"], "not-iced", "{v}");
    assert!(v[0]["detail"].as_str().unwrap().contains("c.txt"), "{v}");
    assert!(git(&w.origin, &["for-each-ref", "refs/heads/stack"]).is_empty());
    assert!(!calls(&w).contains("-X POST"));
}

#[test]
fn no_plan_and_empathic_are_reported_and_send_nothing() {
    let w = world();
    let v = watch(&w, &targets(&w, "o/r", false));
    assert_eq!(v[0]["state"], "no-plan", "{v}");
    let v = watch(&w, &targets(&w, "empathic/toolpath", true));
    assert_eq!(v[0]["state"], "failed", "{v}");
    assert!(
        v[0]["detail"].as_str().unwrap().contains("never watched"),
        "{v}"
    );
    assert!(git(&w.origin, &["for-each-ref", "refs/heads/stack"]).is_empty());
    assert!(!calls(&w).contains("-X POST"));
}

#[test]
fn a_push_to_a_slice_branch_while_the_pass_bakes_is_not_overwritten() {
    let w = world();
    // someone pushes stack/1-one while the pass is building: the gate stands in for that window
    let theirs = git(&w.origin, &["rev-parse", "main"]);
    let t = targets(&w, "o/r", true);
    let plan = w.root.join("cake-x/plan.toml");
    let gate = format!(
        "gate = \"git --git-dir='{}' update-ref refs/heads/stack/1-one {theirs}\"\n",
        w.origin.display()
    );
    std::fs::write(
        &plan,
        PLAN.replacen("[meta]\n", &format!("[meta]\n{gate}"), 1),
    )
    .unwrap();
    let v = watch(&w, &t);
    assert_eq!(v[0]["state"], "failed", "the lease refuses the push: {v}");
    assert_eq!(
        git(&w.origin, &["rev-parse", "stack/1-one"]),
        theirs,
        "their push is still there"
    );
    assert!(!calls(&w).contains("-X POST"), "{}", calls(&w));
}

#[test]
fn a_plan_on_a_trunk_other_than_main_is_watched_on_that_trunk() {
    // no main anywhere: the plan stands on develop and names no `[meta] trunk`, so its trunk is
    // its base (as serve and land read it), not main
    let w = world_on("develop");
    let plan = PLAN.replace("base='main'\ntrunk='main'\n", "base='develop'\n");
    let t = targets_with(&w, "o/r", Some(&plan));
    let v = watch(&w, &t);
    assert_eq!(v[0]["state"], "served", "{v}");
    assert!(
        calls(&w).contains("-X POST repos/o/r/pulls"),
        "{}",
        calls(&w)
    );
}

/// GitHub names a repository without regard to case: `Empathic/toolpath` is empathic's too, and
/// nothing is pushed or sent for it.
#[test]
fn empathic_is_never_watched_however_the_owner_is_cased() {
    for repo in ["Empathic/toolpath", "EMPATHIC/toolpath"] {
        let w = world();
        let v = watch(&w, &targets(&w, repo, true));
        assert_eq!(v[0]["state"], "failed", "{v}");
        assert!(
            v[0]["detail"].as_str().unwrap().contains("never watched"),
            "{v}"
        );
        assert!(git(&w.origin, &["for-each-ref", "refs/heads/stack"]).is_empty());
        assert!(calls(&w).is_empty(), "{}", calls(&w));
    }
}

/// When GitHub does not say which branch is the default, cake has no trunk to hold a push
/// against, so it pushes nothing and opens nothing. The stand-in gh says "main" otherwise (the
/// world's trunk), as `gh api repos/o/r` does.
#[test]
fn a_default_branch_github_does_not_give_means_nothing_is_pushed() {
    let w = world();
    std::fs::write(w.root.join("no-default"), "").unwrap();
    let t = targets(&w, "o/r", true);
    let o = Command::new(env!("CARGO_BIN_EXE_cake"))
        .current_dir(&w.work)
        .env("CAKE_GH", &w.gh)
        .args(["watch", "--targets", t.to_str().unwrap(), "--state"])
        .arg(w.root.join("state"))
        .arg("--json")
        .output()
        .unwrap();
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(said.contains("could not be read from GitHub"), "{said}");
    let heads = git(&w.origin, &["for-each-ref", "--format=%(refname)", "refs/heads"]);
    assert!(
        !heads.contains("refs/heads/stack/") && !heads.contains("refs/heads/pr/"),
        "{heads}"
    );
    assert!(!calls(&w).contains("-X POST"), "{}", calls(&w));
}

/// The trunk guard, end to end: a plan whose trunk carries a slice-branch name, with a slice
/// whose branch is that trunk, passes the `stack/*` prefix check, and is still not pushed.
#[test]
fn a_slice_branch_that_is_the_trunk_is_never_pushed() {
    let w = world_on("stack/trunk");
    let before = git(&w.origin, &["rev-parse", "stack/trunk"]);
    let plan = PLAN
        .replace("base='main'\ntrunk='main'\n", "base='stack/trunk'\n")
        .replace("id='one'\n", "id='one'\nhead='stack/trunk'\n");
    let t = targets_with(&w, "o/r", Some(&plan));
    let o = Command::new(env!("CARGO_BIN_EXE_cake"))
        .current_dir(&w.work)
        .env("CAKE_GH", &w.gh)
        .args(["watch", "--targets", t.to_str().unwrap(), "--state"])
        .arg(w.root.join("state"))
        .arg("--json")
        .output()
        .unwrap();
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(said.contains("is a trunk"), "{said}");
    assert_eq!(git(&w.origin, &["rev-parse", "stack/trunk"]), before);
    assert!(!calls(&w).contains("-X POST"), "{}", calls(&w));
}
