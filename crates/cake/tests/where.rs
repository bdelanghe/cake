//! `cake where`, offline: a checkout whose `origin` is only an address (nothing is fetched), a
//! remote-tracking ref set by hand, and targets files written by the test.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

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

const PLAN: &str = "[meta]\nbase='main'\ntrunk='main'\n[[slice]]\nid='one'\ntitle='one'\ntake=['a.txt']\n[fridge]\ntake=[]\n";

struct World {
    _d: tempfile::TempDir,
    root: PathBuf,
    work: PathBuf,
}

/// main with one commit (also `origin/main`), and the checkout on wip/x one commit above it.
fn world() -> World {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().canonicalize().unwrap();
    let work = root.join("work");
    std::fs::create_dir_all(&work).unwrap();
    git(&work, &["init", "-q", "-b", "main"]);
    git(&work, &["config", "user.email", "t@t"]);
    git(&work, &["config", "user.name", "t"]);
    git(
        &work,
        &["remote", "add", "origin", "https://github.com/acme/widget.git"],
    );
    std::fs::write(work.join("a.txt"), "a\n").unwrap();
    git(&work, &["add", "-A"]);
    git(&work, &["commit", "-qm", "base"]);
    git(&work, &["update-ref", "refs/remotes/origin/main", "main"]);
    git(&work, &["checkout", "-qb", "wip/x"]);
    std::fs::write(work.join("a.txt"), "a\nA\n").unwrap();
    git(&work, &["add", "-A"]);
    git(&work, &["commit", "-qm", "wip: all"]);
    World {
        _d: d,
        root,
        work,
    }
}

/// `cake where` in `dir`, with no targets file of the machine's in reach.
fn cake_where(w: &World, dir: &Path, extra: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_cake"))
        .current_dir(dir)
        .env_remove("CAKE_TARGETS")
        .env("HOME", w.root.join("home"))
        .env("XDG_STATE_HOME", w.root.join("state"))
        .arg("where")
        .args(extra)
        .output()
        .unwrap()
}

fn json(w: &World, extra: &[&str]) -> serde_json::Value {
    let mut a = extra.to_vec();
    a.push("--json");
    let o = cake_where(w, &w.work, &a);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    serde_json::from_slice(&o.stdout).unwrap()
}

fn write_plan(w: &World) {
    std::fs::create_dir_all(w.work.join("cake/slice")).unwrap();
    std::fs::write(w.work.join("cake/slice/pr.toml"), PLAN).unwrap();
}

#[test]
fn a_wip_on_its_base_with_a_plan_is_shown_next() {
    let w = world();
    write_plan(&w);
    let v = json(&w, &[]);
    assert_eq!(v["directory"], w.work.to_str().unwrap());
    assert_eq!(v["repository"], "acme/widget");
    assert_eq!(v["branch"], "wip/x");
    assert_eq!(v["wip"], "wip/x");
    assert_eq!(v["base"], "origin/main");
    assert_eq!(v["on_base"], true);
    assert_eq!(
        v["plan"],
        w.work.join("cake/slice/pr.toml").to_str().unwrap()
    );
    assert_eq!(v["next"], "cake show --wip wip/x --plan cake/slice/pr.toml");
    // no targets file was given and the machine's own is out of reach: served is not known
    assert_eq!(v["targets"], serde_json::json!([]));
    assert_eq!(v["served"], serde_json::json!([]));
    let o = cake_where(&w, &w.work, &[]);
    let text = String::from_utf8(o.stdout).unwrap();
    assert!(text.contains("served: unknown (no targets file"), "{text}");
    assert!(text.contains("wip: wip/x, on origin/main\n"), "{text}");
    assert!(
        text.contains("next: cake show --wip wip/x --plan cake/slice/pr.toml\n"),
        "{text}"
    );
}

#[test]
fn the_live_plan_is_found_before_the_slice_plan() {
    let w = world();
    write_plan(&w);
    std::fs::create_dir_all(w.work.join("cake/live")).unwrap();
    std::fs::write(w.work.join("cake/live/pr.toml"), PLAN).unwrap();
    let v = json(&w, &[]);
    assert_eq!(v["plan"], w.work.join("cake/live/pr.toml").to_str().unwrap());
}

#[test]
fn a_wip_behind_its_base_is_sent_to_stand() {
    let w = world();
    write_plan(&w);
    // origin/main moves on without the wip
    git(&w.work, &["checkout", "-q", "main"]);
    std::fs::write(w.work.join("c.txt"), "c\n").unwrap();
    git(&w.work, &["add", "c.txt"]);
    git(&w.work, &["commit", "-qm", "main moves"]);
    git(&w.work, &["update-ref", "refs/remotes/origin/main", "main"]);
    git(&w.work, &["checkout", "-q", "wip/x"]);
    let v = json(&w, &[]);
    assert_eq!(v["on_base"], false);
    assert_eq!(v["next"], "cake stand --wip wip/x --plan cake/slice/pr.toml");
}

#[test]
fn no_plan_means_draft_one() {
    let w = world();
    let v = json(&w, &[]);
    assert_eq!(v["plan"], serde_json::Value::Null);
    assert_eq!(v["next"], "cake plan --wip wip/x");
}

#[test]
fn the_trunk_is_not_a_wip() {
    let w = world();
    write_plan(&w);
    git(&w.work, &["checkout", "-q", "main"]);
    let v = json(&w, &[]);
    assert_eq!(v["branch"], "main");
    assert_eq!(v["wip"], serde_json::Value::Null);
    assert_eq!(v["on_base"], serde_json::Value::Null);
}

#[test]
fn a_targets_file_says_whether_and_from_where_it_is_served() {
    let w = world();
    let cake_dir = w.root.join("cakes/widget");
    std::fs::create_dir_all(&cake_dir).unwrap();
    std::fs::write(cake_dir.join("plan.toml"), PLAN).unwrap();
    let elsewhere = w.root.join("other-clone");
    let t = w.root.join("targets.toml");
    std::fs::write(
        &t,
        format!(
            "[[wip]]\nrepo = 'acme/widget'\nclone = '{}'\nbranch = 'wip/y'\ndir = '{}'\n\n\
             [[wip]]\nrepo = 'acme/widget'\nclone = '{}'\nbranch = 'wip/x'\ndir = '{}'\n\n\
             [[wip]]\nrepo = 'acme/gadget'\nclone = '{}'\nbranch = 'wip/x'\ndir = '{}'\n",
            elsewhere.display(),
            w.root.join("cakes/none").display(),
            w.work.display(),
            cake_dir.display(),
            w.root.join("gadget").display(),
            w.root.join("cakes/gadget").display(),
        ),
    )
    .unwrap();
    let v = json(&w, &["--targets", t.to_str().unwrap()]);
    let served = v["served"].as_array().unwrap();
    // the other repository is not listed; this clone comes first
    assert_eq!(served.len(), 2, "{v}");
    assert_eq!(served[0]["here"], true);
    assert_eq!(served[0]["branch"], "wip/x");
    assert_eq!(served[1]["here"], false);
    assert_eq!(served[1]["clone"], elsewhere.to_str().unwrap());
    // the serving cake's plan, by its full path (it is outside the checkout)
    let plan = cake_dir.join("plan.toml");
    assert_eq!(v["plan"], plan.to_str().unwrap());
    assert_eq!(
        v["next"],
        format!("cake show --wip wip/x --plan {}", plan.display())
    );
    let o = cake_where(&w, &w.work, &["--targets", t.to_str().unwrap()]);
    let text = String::from_utf8(o.stdout).unwrap();
    assert!(
        text.contains("served: yes, acme/widget wip/x from this directory"),
        "{text}"
    );
    assert!(
        text.contains("served: yes, acme/widget wip/y from another clone"),
        "{text}"
    );

    // a targets file that names other repositories only
    let t2 = w.root.join("targets2.toml");
    std::fs::write(
        &t2,
        format!(
            "[[wip]]\nrepo = 'acme/gadget'\nclone = '{}'\nbranch = 'wip/x'\ndir = '{}'\n",
            w.root.join("gadget").display(),
            w.root.join("cakes/gadget").display(),
        ),
    )
    .unwrap();
    let o = cake_where(&w, &w.work, &["--targets", t2.to_str().unwrap()]);
    let text = String::from_utf8(o.stdout).unwrap();
    assert!(text.contains("served: no (not named in "), "{text}");
}

/// The GitHub account: the one a targets file declares for the repository (a `[[wip]]` that names
/// it), names compared without regard to case, shown as what cake's GitHub calls act as (its pushes
/// do not); a `[[bakehouse]] gh_user` (the shop's reading token) declares none; a declaration that
/// cannot be used is an error, not the shell's account.
#[test]
fn it_names_the_github_account_declared_for_the_repository_and_what_acts_as_it() {
    let w = world();
    write_plan(&w);
    // none declared
    let v = json(&w, &[]);
    assert_eq!(v["github"], serde_json::Value::Null);
    let text = String::from_utf8(cake_where(&w, &w.work, &[]).stdout).unwrap();
    assert!(text.contains("github account: not declared ("), "{text}");
    // a bakehouse's gh_user reads the shop; it is no account to act as
    let t = w.root.join("accounts.toml");
    let ts = t.to_str().unwrap();
    std::fs::write(&t, "[[bakehouse]]\nowner = 'ACME'\ngh_user = 'dana'\n").unwrap();
    let v = json(&w, &["--targets", ts]);
    assert_eq!(v["github"], serde_json::Value::Null, "{v}");
    let text = String::from_utf8(cake_where(&w, &w.work, &["--targets", ts]).stdout).unwrap();
    assert!(text.contains("github account: not declared ("), "{text}");
    assert!(!text.contains("dana"), "{text}");
    // the repository's own [[wip]], spelled in another case; the bakehouse beside it changes nothing
    std::fs::write(
        &t,
        "[[bakehouse]]\nowner = 'acme'\ngh_user = 'dana'\n\n[[wip]]\nrepo = 'Acme/Widget'\nclone = '/x'\nbranch = 'wip/x'\ndir = '/x/cake'\ngh_user = 'widget-bot'\n",
    )
    .unwrap();
    let v = json(&w, &["--targets", ts]);
    assert_eq!(v["github"]["account"], "widget-bot");
    assert!(
        v["github"]["by"]
            .as_str()
            .unwrap()
            .starts_with("[[wip]] repo = \"Acme/Widget\" in "),
        "{v}"
    );
    let text = String::from_utf8(cake_where(&w, &w.work, &["--targets", ts]).stdout).unwrap();
    let line = text
        .lines()
        .find(|l| l.starts_with("github account: "))
        .unwrap_or_default();
    assert!(
        line.starts_with("github account: widget-bot declared (by [[wip]] repo = \"Acme/Widget\" in ")
            && line.ends_with(
                "): cake's GitHub calls with --github gh act as it; pushes still use the shell's git credentials"
            ),
        "{text}"
    );
    // a declaration that cannot be used: an error, and no account line
    std::fs::write(
        &t,
        "[[wip]]\nrepo = 'acme/widget'\nclone = '/x'\nbranch = 'wip/x'\ndir = '/x/cake'\ngh_user = ''\n",
    )
    .unwrap();
    let o = cake_where(&w, &w.work, &["--targets", ts]);
    assert!(!o.status.success());
    let said = String::from_utf8_lossy(&o.stderr);
    assert!(said.contains("not a GitHub login"), "{said}");
    assert!(!String::from_utf8_lossy(&o.stdout).contains("github account:"));
}

/// The example in docs/reference.md, "The GitHub account", is a targets file `cake where` reads:
/// copied as it is (its repository named as this checkout's), it declares its account.
#[test]
fn the_docs_example_of_the_account_is_a_targets_file_that_parses() {
    let w = world();
    write_plan(&w);
    let docs = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/reference.md"),
    )
    .unwrap();
    let section = docs.split("\n## The GitHub account\n").nth(1).unwrap();
    let example = section
        .split("```toml\n")
        .nth(1)
        .and_then(|s| s.split("```").next())
        .unwrap();
    assert!(example.contains("repo = \"acme/lamp\""), "{example}");
    let t = w.root.join("docs-example.toml");
    std::fs::write(&t, example.replace("acme/lamp", "acme/widget")).unwrap();
    let o = cake_where(&w, &w.work, &["--targets", t.to_str().unwrap()]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let text = String::from_utf8(o.stdout).unwrap();
    assert!(text.contains("github account: lamp-bot declared (by [[wip]]"), "{text}");
}

#[test]
fn it_answers_from_a_subdirectory_and_changes_nothing() {
    let w = world();
    write_plan(&w);
    git(&w.work, &["add", "-A"]);
    git(&w.work, &["commit", "-qm", "plan"]);
    let sub = w.work.join("deep/er");
    std::fs::create_dir_all(&sub).unwrap();
    let state = |w: &World| {
        (
            git(&w.work, &["for-each-ref"]),
            git(&w.work, &["status", "--porcelain", "--untracked-files=all"]),
            git(&w.work, &["rev-parse", "HEAD"]),
        )
    };
    let before = state(&w);
    let o = cake_where(&w, &sub, &["--json"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["directory"], w.work.to_str().unwrap());
    assert_eq!(v["next"], "cake show --wip wip/x --plan cake/slice/pr.toml");
    assert_eq!(state(&w), before);
    assert!(!w.root.join("home").exists());
    assert!(!w.root.join("state").exists());
}

#[test]
fn outside_a_checkout_or_with_a_bad_targets_file_it_fails() {
    let w = world();
    let outside = w.root.join("plain");
    std::fs::create_dir_all(&outside).unwrap();
    let o = Command::new(env!("CARGO_BIN_EXE_cake"))
        .current_dir(&outside)
        .env("GIT_CEILING_DIRECTORIES", &w.root)
        .env_remove("CAKE_TARGETS")
        .env("HOME", w.root.join("home"))
        .env("XDG_STATE_HOME", w.root.join("state"))
        .arg("where")
        .output()
        .unwrap();
    assert!(!o.status.success());
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("not in a git checkout"),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );

    let missing = w.root.join("no-such-targets.toml");
    let o = cake_where(&w, &w.work, &["--targets", missing.to_str().unwrap()]);
    assert!(!o.status.success());
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("targets file"),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
}
