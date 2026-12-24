//! `cake watch` end to end, offline: a bare "origin" holding main and a wip branch, a stand-in gh
//! that answers from it, and real pushes.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

/// `$XDG_STATE_HOME` for every cake run here, never the host's: a watch pass asks for fresh shop
/// snapshots beside the ones in `$XDG_STATE_HOME/cake-serve/ui`, and none live here.
const NO_STATE: &str = concat!(env!("CARGO_TARGET_TMPDIR"), "/xdg-state");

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

const PLAN: &str = "[meta]\nbase='main'\ntrunk='main'\nbranch='stack/{n}-{id}'\n[[slice]]\nid='one'\ntake=['a.txt']\n[[slice]]\nid='two'\ntake=['b.txt']\n[fridge]\ntake=[]\nnever=['.qual']\n";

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
             *\\ repos/o/r\\ -i) if [ -e '{root}/no-default' ]; then printf 'HTTP/2.0 404 Not Found\\n\\n{{}}'; else printf 'HTTP/2.0 200 OK\\n\\n{{\"default_branch\":\"{trunk}\",\"full_name\":\"o/r\"}}'; fi ;;\n\
             *\\ repos/empathic/r\\ -i) d=$(cat '{root}/default' 2>/dev/null || echo {trunk}); n=$(cat '{root}/full_name' 2>/dev/null || echo empathic/r); printf 'HTTP/2.0 200 OK\\n\\n{{\"default_branch\":\"%s\",\"full_name\":\"%s\"}}' \"$d\" \"$n\" ;;\n\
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
        .env("XDG_STATE_HOME", NO_STATE)
        .env("CAKE_GH", &w.gh)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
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

/// A targets file whose one entry carries `extra` (`stand = true`, `serve = false`), with the plan
/// on `origin/main`: a stood wip is iced against the main it was stood on, not the clone's own
/// (old) main.
fn standing(w: &World, repo: &str, extra: &str) -> PathBuf {
    let t = targets_with(w, repo, Some(&PLAN.replace("base='main'", "base='origin/main'")));
    let mut s = std::fs::read_to_string(&t).unwrap();
    s += extra;
    std::fs::write(&t, s).unwrap();
    t
}

/// Someone else moves main on origin, from a clone of their own: `file` becomes `text`. The new
/// main's commit.
fn move_main(w: &World, file: &str, text: &str) -> String {
    let seed = w.root.join("seed");
    if !seed.exists() {
        git(
            &w.root,
            &["clone", "-q", w.origin.to_str().unwrap(), seed.to_str().unwrap()],
        );
        git(&seed, &["config", "user.email", "s@s"]);
        git(&seed, &["config", "user.name", "s"]);
        git(&seed, &["checkout", "-q", "main"]);
    }
    git(&seed, &["pull", "-q", "--ff-only", "origin", "main"]);
    std::fs::write(seed.join(file), text).unwrap();
    git(&seed, &["add", "-A"]);
    git(&seed, &["commit", "-qm", "main moves"]);
    git(&seed, &["push", "-q", "origin", "main"]);
    git(&seed, &["rev-parse", "HEAD"])
}

fn heads(w: &World) -> String {
    git(
        &w.origin,
        &["for-each-ref", "--format=%(refname) %(objectname)", "refs/heads"],
    )
}

fn record(w: &World) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(w.root.join("cake-x/stand.json")).unwrap())
        .unwrap()
}

/// What `stand = true` is for: main moves between two passes, and the second pass stands the wip
/// on it, re-ices, pushes it with a lease and serves the stood wip. Its record says stood, so the
/// attention page raises no "behind" item; a third pass has nothing to do.
#[test]
fn main_moving_between_two_passes_is_stood_pushed_and_served_by_the_next_pass() {
    let w = world();
    let t = standing(&w, "o/r", "stand = true\n");
    let v = watch(&w, &t);
    assert_eq!(v[0]["stand"]["state"], "not-behind", "{v}");
    assert_eq!(v[0]["state"], "served", "{v}");
    let old = git(&w.origin, &["rev-parse", "wip/x"]);
    let main = move_main(&w, "d.txt", "d\n");
    let v = watch(&w, &t);
    assert_eq!(v[0]["stand"]["state"], "stood-and-pushed", "{v}");
    assert_eq!(v[0]["stand"]["from"], old.as_str(), "leased on what origin held: {v}");
    let new = git(&w.origin, &["rev-parse", "wip/x"]);
    assert_ne!(new, old);
    // the wip on origin has the new main (merge-base fails the helper otherwise)
    git(&w.origin, &["merge-base", "--is-ancestor", &main, &new]);
    assert_eq!(git(&w.work, &["rev-parse", "wip/x"]), new);
    assert_eq!(v[0]["state"], "served", "the stood wip is served: {v}");
    assert_eq!(v[0]["head"], new.as_str(), "{v}");
    assert_eq!(record(&w)["state"], "stood-and-pushed");
    // nothing moved since: nothing to stand, nothing to send
    let v = watch(&w, &t);
    assert_eq!(v[0]["stand"]["state"], "not-behind", "{v}");
    assert_eq!(v[0]["state"], "unchanged", "{v}");
    assert_eq!(git(&w.origin, &["rev-parse", "wip/x"]), new);
}

/// Main asks for typed words and the wip is not stood on it yet: nothing is served.
#[test]
fn a_wip_whose_trunk_asks_for_typed_words_is_not_served() {
    let w = world();
    let t = targets(&w, "o/r", true);
    move_main(&w, "d.txt", "d\n");
    std::fs::create_dir_all(w.root.join("seed/cake")).unwrap();
    move_main(&w, "cake/pr-text.toml", "record = \"pr-words/v1\"\n");
    let before = heads(&w);
    let v = watch(&w, &t);
    assert_eq!(v[0]["state"], "not-served", "{v}");
    assert_eq!((heads(&w), calls(&w)), (before, String::new()));
}

/// Another standing run holds the clone, pass after pass, after a stand that conflicted. Each
/// skipped pass says so in its detail (not "did not finish") and keeps the conflict's record, so
/// the page still shows the real failure; only the skip count moves. The third skip in a row is
/// no blip: it is recorded as a stand that did not finish.
#[test]
fn skipped_stands_keep_the_last_real_record_until_the_third_in_a_row() {
    let w = world();
    let t = standing(&w, "o/r", "stand = true\n");
    assert_eq!(watch(&w, &t)[0]["state"], "served");
    move_main(&w, "a.txt", "a\nM\n");
    let v = watch(&w, &t);
    assert_eq!(v[0]["stand"]["state"], "left-untouched", "{v}");
    let conflict = record(&w);
    assert!(conflict["reason"].as_str().unwrap().contains("conflict"), "{conflict}");
    // a conflict on a main that has not moved since is not stood again (stand_base::unmoved), so
    // main moves once more: each pass below would stand, and finds the clone's lock held
    move_main(&w, "c.txt", "c\n");
    let lock = w.work.join(".git/cake-stand.lock");
    let holder = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock)
        .unwrap();
    holder.lock().unwrap();
    for n in 1..=2u64 {
        let v = watch(&w, &t);
        assert_eq!(v[0]["stand"]["transient"], "lock", "{v}");
        assert!(
            v[0]["detail"].as_str().unwrap().starts_with("the stand was skipped this pass"),
            "{v}"
        );
        let r = record(&w);
        assert_eq!(r["reason"], conflict["reason"], "the real failure stays: {r}");
        assert_eq!(r["at"], conflict["at"], "{r}");
        assert!(r.get("transient").is_none(), "{r}");
        assert_eq!(r["skips"], n, "{r}");
        assert!(r["last_skip"].as_str().unwrap().contains("another standing run"), "{r}");
    }
    let v = watch(&w, &t);
    assert!(v[0]["stand"].get("transient").is_none(), "{v}");
    assert!(v[0]["detail"].as_str().unwrap().starts_with("the stand did not finish"), "{v}");
    let r = record(&w);
    assert_eq!(r["state"], "left-untouched", "{r}");
    assert!(r.get("transient").is_none(), "{r}");
    assert_eq!(r["skips"], 3, "{r}");
    assert!(r["reason"].as_str().unwrap().contains("skipped 3 passes in a row"), "{r}");
}

/// Origin no longer has the wip: a real failure, not a skip. The record carries no `transient`
/// (so the page raises the item) and the pass says the stand did not finish.
#[test]
fn origin_without_the_wip_is_recorded_as_a_real_failure() {
    let w = world();
    let t = standing(&w, "o/r", "stand = true\n");
    assert_eq!(watch(&w, &t)[0]["state"], "served");
    git(&w.origin, &["update-ref", "-d", "refs/heads/wip/x"]);
    let v = watch(&w, &t);
    assert!(v[0]["stand"].get("transient").is_none(), "{v}");
    assert!(v[0]["detail"].as_str().unwrap().starts_with("the stand did not finish"), "{v}");
    let r = record(&w);
    assert_eq!(r["state"], "left-untouched", "{r}");
    assert!(r.get("transient").is_none(), "{r}");
    assert!(r["reason"].as_str().unwrap().contains("origin has no wip/x"), "{r}");
}

/// Another standing run holds the clone: the pass skips the stand, says so in its detail as
/// skipped and tried again next pass (not "did not finish"), and with no earlier record the
/// record written carries `transient: "lock"`, so the page raises no item of its own for it.
#[test]
fn a_stand_skipped_for_a_held_lock_is_named_as_skipped_in_the_pass() {
    let w = world();
    let t = standing(&w, "o/r", "stand = true\n");
    assert_eq!(watch(&w, &t)[0]["state"], "served");
    std::fs::remove_file(w.root.join("cake-x/stand.json")).unwrap();
    move_main(&w, "d.txt", "d\n");
    let lock = w.work.join(".git/cake-stand.lock");
    let holder = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock)
        .unwrap();
    holder.lock().unwrap();
    let local = git(&w.work, &["rev-parse", "wip/x"]);
    let v = watch(&w, &t);
    assert_eq!(v[0]["stand"]["state"], "left-untouched", "{v}");
    assert_eq!(v[0]["stand"]["transient"], "lock", "{v}");
    let detail = v[0]["detail"].as_str().unwrap();
    assert!(
        detail.starts_with("the stand was skipped this pass (another standing run holds the clone) and is tried again next pass"),
        "{detail}"
    );
    assert_eq!(git(&w.work, &["rev-parse", "wip/x"]), local, "the wip was left to the holder");
}

/// A stand that conflicts leaves the wip exactly as it was, names the reason in the pass and in
/// the record (the attention item), and the pass goes on to serve.
#[test]
fn a_stand_that_conflicts_leaves_the_wip_and_the_pass_goes_on() {
    let w = world();
    let t = standing(&w, "o/r", "stand = true\n");
    assert_eq!(watch(&w, &t)[0]["state"], "served");
    let (origin_wip, local_wip) = (
        git(&w.origin, &["rev-parse", "wip/x"]),
        git(&w.work, &["rev-parse", "wip/x"]),
    );
    let before = heads(&w);
    // main changes the line the wip changed
    move_main(&w, "a.txt", "a\nM\n");
    let v = watch(&w, &t);
    assert_eq!(v[0]["stand"]["state"], "left-untouched", "{v}");
    let why = v[0]["stand"]["reason"].as_str().unwrap();
    assert!(why.contains("conflict") && why.contains("a.txt"), "{why}");
    // the pass still ran its serving steps: the wip did not move, so there is nothing new to send
    assert_eq!(v[0]["state"], "unchanged", "{v}");
    assert!(v[0]["detail"].as_str().unwrap().starts_with("the stand did not finish"), "{v}");
    assert_eq!(git(&w.origin, &["rev-parse", "wip/x"]), origin_wip);
    assert_eq!(git(&w.work, &["rev-parse", "wip/x"]), local_wip);
    assert_eq!(git(&w.work, &["status", "--porcelain"]), "");
    let others = |h: String| -> Vec<String> {
        h.lines()
            .filter(|l| !l.starts_with("refs/heads/main "))
            .map(String::from)
            .collect()
    };
    assert_eq!(others(heads(&w)), others(before), "nothing but their main moved on origin");
    assert!(
        git(&w.work, &["for-each-ref", "refs/heads/stand"]).is_empty(),
        "no side ref is written"
    );
    let r = record(&w);
    assert_eq!(r["state"], "left-untouched");
    assert!(r["reason"].as_str().unwrap().contains("a.txt"), "{r}");
    // the next pass says the same, in the same one record
    let v = watch(&w, &t);
    assert_eq!(v[0]["stand"]["state"], "left-untouched", "{v}");
    assert_eq!(record(&w)["state"], "left-untouched");
}

/// Empathic: watch never serves it, but an entry with `stand = true` is stood and re-iced in its
/// clone and never pushed; the record says the push waits for the signature. Nothing reaches
/// GitHub, no branch is pushed.
#[test]
fn an_empathic_entry_is_stood_in_its_clone_never_pushed_and_never_served() {
    let w = world();
    let t = standing(&w, "empathic/r", "stand = true\n");
    let main = move_main(&w, "d.txt", "d\n");
    let before = heads(&w);
    let old = git(&w.work, &["rev-parse", "wip/x"]);
    let v = watch(&w, &t);
    assert_eq!(v[0]["stand"]["state"], "stood-push-waits-signature", "{v}");
    assert!(v[0]["stand"]["reason"].as_str().unwrap().contains("signature"), "{v}");
    assert_eq!(v[0]["state"], "stand-only", "{v}");
    let stood = git(&w.work, &["rev-parse", "wip/x"]);
    assert_ne!(stood, old);
    git(&w.work, &["merge-base", "--is-ancestor", &main, &stood]);
    assert!(w.root.join("cake-x/cake.lock").is_file(), "re-iced");
    assert_eq!(heads(&w), before, "nothing pushed");
    assert!(calls(&w).is_empty(), "nothing asked of GitHub: {}", calls(&w));
    assert_eq!(record(&w)["state"], "stood-push-waits-signature");
    let backups = || git(&w.work, &["for-each-ref", "--format=%(refname) %(objectname)", "refs/heads/backup"]);
    let (lock, backups_before) = (std::fs::read(w.root.join("cake-x/cake.lock")).unwrap(), backups());
    // again: still waiting, still nothing sent, and nothing in the clone moved: the stood wip is
    // not stood again, no new backup branch, the same re-ice
    let v = watch(&w, &t);
    assert_eq!(v[0]["stand"]["state"], "stood-push-waits-signature", "{v}");
    assert_eq!(heads(&w), before);
    assert!(calls(&w).is_empty(), "{}", calls(&w));
    assert_eq!(git(&w.work, &["rev-parse", "wip/x"]), stood, "the local wip is where pass 1 stood it");
    assert_eq!(backups(), backups_before, "no new backup branch");
    assert_eq!(std::fs::read(w.root.join("cake-x/cake.lock")).unwrap(), lock);
}

/// `stand_record`: the record is written to the file the entry names (its directory created),
/// with the stand's time, and not beside the plan.
#[test]
fn the_stand_record_is_written_where_the_entry_names_it() {
    let w = world();
    let to = w.root.join("records/deep/r.json");
    let t = standing(&w, "o/r", &format!("stand = true\nstand_record = '{}'\n", to.display()));
    move_main(&w, "d.txt", "d\n");
    let v = watch(&w, &t);
    assert_eq!(v[0]["stand"]["state"], "stood-and-pushed", "{v}");
    let r: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&to).unwrap()).unwrap();
    assert_eq!(r["state"], "stood-and-pushed");
    assert!(r["at"].as_u64().is_some_and(|t| t > 1_700_000_000), "{r}");
    assert!(!w.root.join("cake-x/stand.json").exists(), "nothing beside the plan");
}

/// An entry with only `stand_record` (no `stand = true`) is never stood: main moving leaves the
/// wip as it is, and no record is written.
#[test]
fn an_entry_with_only_a_stand_record_is_never_stood() {
    let w = world();
    let to = w.root.join("records/r.json");
    let t = standing(&w, "o/r", &format!("stand_record = '{}'\n", to.display()));
    let local = git(&w.work, &["rev-parse", "wip/x"]);
    move_main(&w, "d.txt", "d\n");
    let v = watch(&w, &t);
    assert!(v[0]["stand"].is_null(), "{v}");
    assert_eq!(git(&w.work, &["rev-parse", "wip/x"]), local);
    assert!(!to.exists());
}

/// `serve = false`: the entry stands and pushes the wip only. No slice branch, no PR.
#[test]
fn a_stand_only_entry_pushes_the_wip_and_nothing_else() {
    let w = world();
    let t = standing(&w, "o/r", "stand = true\nserve = false\n");
    let main = move_main(&w, "d.txt", "d\n");
    let v = watch(&w, &t);
    assert_eq!(v[0]["stand"]["state"], "stood-and-pushed", "{v}");
    assert_eq!(v[0]["state"], "stand-only", "{v}");
    let new = git(&w.origin, &["rev-parse", "wip/x"]);
    git(&w.origin, &["merge-base", "--is-ancestor", &main, &new]);
    assert_eq!(
        git(&w.origin, &["for-each-ref", "--format=%(refname)", "refs/heads"]),
        "refs/heads/main\nrefs/heads/wip/x",
        "only the wip was pushed"
    );
    let c = calls(&w);
    for m in ["POST", "PATCH", "PUT", "DELETE"] {
        assert!(!c.contains(&format!("-X {m}")), "{c}");
    }
}

/// Not opted in: today's behaviour. Main moves, the wip stays behind, nothing stands it and no
/// stand record is written.
#[test]
fn without_stand_a_wip_main_left_behind_is_left_as_today() {
    let w = world();
    let t = standing(&w, "o/r", "");
    assert_eq!(watch(&w, &t)[0]["state"], "served");
    let old = git(&w.origin, &["rev-parse", "wip/x"]);
    move_main(&w, "d.txt", "d\n");
    let v = watch(&w, &t);
    assert!(v[0].get("stand").is_none(), "{v}");
    assert_eq!(v[0]["state"], "unchanged", "{v}");
    assert_eq!(git(&w.origin, &["rev-parse", "wip/x"]), old);
    assert!(!w.root.join("cake-x/stand.json").exists());
}

/// No write call reached GitHub: the log holds reads only.
fn no_gh_writes(w: &World) {
    let c = calls(w);
    for m in ["POST", "PATCH", "PUT", "DELETE"] {
        assert!(!c.contains(&format!("-X {m}")), "{c}");
    }
    assert!(!c.contains("pulls"), "{c}");
}

/// A pre-push hook in the clone: runs after cake read origin and before git sends.
fn pre_push(w: &World, body: &str) {
    std::fs::create_dir_all(w.work.join(".git/hooks")).unwrap();
    script(
        &w.work.join(".git/hooks/pre-push"),
        &format!("#!/bin/sh\n{body}\n"),
    );
}

/// The audit file of pushes without a signature, in the watch state directory.
fn audit(w: &World) -> PathBuf {
    w.root.join("state/unattended-wip-push.jsonl")
}

/// `unattended_wip_push` declared, and equal to the entry's wip, but origin is not the declared
/// repository on github.com (here: a local bare repository, as in every test). The push is
/// refused before anything is written or sent: no audit line, git never runs the push (the
/// pre-push hook never fires), origin is as it was. The stand and its re-ice stay in the clone,
/// recorded as stood; the next pass is refused the same way and moves nothing. The passing path,
/// a push to github.com, cannot run in a test: it is tested up to this check.
#[test]
fn a_declared_empathic_wip_whose_origin_is_not_the_repository_on_github_is_refused() {
    let w = world();
    let t = standing(
        &w,
        "empathic/r",
        "stand = true\nserve = true\nunattended_wip_push = 'wip/x'\n",
    );
    let fired = w.root.join("hook-fired");
    pre_push(&w, &format!("touch '{}'\nexit 0", fired.display()));
    move_main(&w, "d.txt", "d\n");
    let before = heads(&w);
    let v = watch(&w, &t);
    assert_eq!(v[0]["stand"]["state"], "stood-push-refused", "{v}");
    assert_eq!(v[0]["state"], "failed", "never served: {v}");
    let why = v[0]["stand"]["reason"].as_str().unwrap();
    assert!(why.contains("which is not github.com/empathic/r"), "{why}");
    assert_eq!(v[0]["stand"]["unsigned"], false, "{v}");
    assert_eq!(heads(&w), before, "nothing pushed");
    assert!(!fired.exists(), "git push never ran");
    assert!(!audit(&w).exists(), "nothing was about to be sent, so nothing was written down");
    no_gh_writes(&w);
    let stood = git(&w.work, &["rev-parse", "wip/x"]);
    assert_eq!(git(&w.work, &["rev-parse", "refs/cake/stood/wip/x"]), stood, "the finished stand is recorded");
    // the next pass: the stood wip is not stood again, and the push is refused the same way
    let v = watch(&w, &t);
    assert_eq!(v[0]["stand"]["state"], "stood-push-refused", "{v}");
    assert!(v[0]["stand"]["reason"].as_str().unwrap().contains("not github.com/empathic/r"), "{v}");
    assert_eq!(git(&w.work, &["rev-parse", "wip/x"]), stood);
    assert_eq!(heads(&w), before);
    assert!(!fired.exists() && !audit(&w).exists());
}

/// S3: under the declaration only a wip whose stand AND re-ice finished in this clone is pushed.
/// A local wip that is not the recorded stand (here the record is gone) waits for the signature,
/// with the reason, and nothing is sent.
#[test]
fn a_declared_wip_no_finished_stand_recorded_waits_for_the_signature() {
    let w = world();
    let t = standing(&w, "empathic/r", "stand = true\nunattended_wip_push = 'wip/x'\n");
    move_main(&w, "d.txt", "d\n");
    let before = heads(&w);
    watch(&w, &t);
    git(&w.work, &["update-ref", "-d", "refs/cake/stood/wip/x"]);
    let v = watch(&w, &t);
    assert_eq!(v[0]["stand"]["state"], "stood-push-waits-signature", "{v}");
    let why = v[0]["stand"]["reason"].as_str().unwrap();
    assert!(why.contains("refs/cake/stood/wip/x") && why.contains("signed order"), "{why}");
    assert_eq!(heads(&w), before);
    assert!(!audit(&w).exists());
}

/// S4: under the declaration a stand starts only from what origin had. After a pass stood the
/// wip in the clone (and its push did not happen), main moves again: the local wip is now ahead of
/// origin's, so it is left for its owner, unmoved.
#[test]
fn a_declared_wip_ahead_of_origin_is_not_stood_again() {
    let w = world();
    let t = standing(&w, "empathic/r", "stand = true\nunattended_wip_push = 'wip/x'\n");
    move_main(&w, "d.txt", "d\n");
    watch(&w, &t);
    let stood = git(&w.work, &["rev-parse", "wip/x"]);
    move_main(&w, "e.txt", "e\n");
    let before = heads(&w);
    let v = watch(&w, &t);
    assert_eq!(v[0]["stand"]["state"], "left-untouched", "{v}");
    let why = v[0]["stand"]["reason"].as_str().unwrap();
    assert!(why.contains("neither origin's wip/x") && why.contains("unattended_wip_push"), "{why}");
    assert_eq!(git(&w.work, &["rev-parse", "wip/x"]), stood, "the wip did not move");
    assert_eq!(heads(&w), before);
}

/// A declaration that is not this entry's wip, or not a wip at all, pushes nothing: the stand
/// stays in the clone, origin is as it was, and the refusal is the attention item, each with its
/// own reason.
#[test]
fn a_declaration_other_than_the_entrys_wip_is_refused_and_origin_is_unchanged() {
    for (declared, said) in [("wip/other", "only the declared branch"), ("main", "not a wip/* branch")] {
        let w = world();
        let t = standing(
            &w,
            "empathic/r",
            &format!("stand = true\nunattended_wip_push = '{declared}'\n"),
        );
        move_main(&w, "d.txt", "d\n");
        let before = heads(&w);
        let v = watch(&w, &t);
        assert_eq!(v[0]["stand"]["state"], "stood-push-refused", "{declared}: {v}");
        assert_eq!(v[0]["state"], "failed", "{declared}: {v}");
        let why = v[0]["stand"]["reason"].as_str().unwrap();
        assert!(why.contains("unattended_wip_push"), "{why}");
        assert!(why.contains(declared) && why.contains(said), "{why}");
        assert_eq!(heads(&w), before, "{declared}: nothing pushed");
        no_gh_writes(&w);
        assert_eq!(record(&w)["state"], "stood-push-refused");
    }
}

/// The declared wip is GitHub's default branch: a trunk, so never pushed, declaration or not.
#[test]
fn a_declared_wip_that_is_the_trunk_is_refused() {
    let w = world();
    std::fs::write(w.root.join("default"), "wip/x").unwrap();
    let t = standing(&w, "empathic/r", "stand = true\nunattended_wip_push = 'wip/x'\n");
    move_main(&w, "d.txt", "d\n");
    let before = heads(&w);
    let v = watch(&w, &t);
    assert_eq!(v[0]["stand"]["state"], "stood-push-refused", "{v}");
    let why = v[0]["stand"]["reason"].as_str().unwrap();
    assert!(why.contains("is a trunk"), "{why}");
    assert_eq!(heads(&w), before);
    no_gh_writes(&w);
}

/// GitHub names the declared repository as another one (renamed or transferred): refused.
#[test]
fn a_declared_wip_whose_repository_github_names_otherwise_is_refused() {
    let w = world();
    std::fs::write(w.root.join("full_name"), "empathic/elsewhere").unwrap();
    let t = standing(&w, "empathic/r", "stand = true\nunattended_wip_push = 'wip/x'\n");
    move_main(&w, "d.txt", "d\n");
    let before = heads(&w);
    let v = watch(&w, &t);
    assert_eq!(v[0]["stand"]["state"], "stood-push-refused", "{v}");
    assert!(
        v[0]["stand"]["reason"].as_str().unwrap().contains("empathic/elsewhere"),
        "{v}"
    );
    assert_eq!(heads(&w), before);
}

/// A declaration without `stand = true` changes nothing: the Empathic entry is never watched, as
/// today, and nothing is pushed or asked of GitHub.
#[test]
fn a_declaration_without_stand_is_today_s_behaviour() {
    let w = world();
    let t = standing(&w, "empathic/r", "unattended_wip_push = 'wip/x'\n");
    move_main(&w, "d.txt", "d\n");
    let before = heads(&w);
    let v = watch(&w, &t);
    assert!(v[0].get("stand").is_none(), "{v}");
    assert_eq!(v[0]["state"], "failed", "{v}");
    assert!(v[0]["detail"].as_str().unwrap().contains("never watched"), "{v}");
    assert_eq!(heads(&w), before);
    assert!(calls(&w).is_empty(), "{}", calls(&w));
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

/// Every cake the watch starts gets the watch's own targets file, absolute, as `$CAKE_TARGETS`,
/// whatever the caller's is: the serve's gh calls see it. Only the watch's own read of the
/// default branch runs with the caller's.
#[test]
fn each_cake_the_watch_starts_gets_its_targets_file() {
    let w = world();
    let t = targets(&w, "o/r", true);
    let seen = w.root.join("targets.seen");
    let gh = w.root.join("gh-seen");
    script(
        &gh,
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$CAKE_TARGETS\" >> '{}'\nexec '{}' \"$@\"\n",
            seen.display(),
            w.gh.display()
        ),
    );
    let o = Command::new(env!("CARGO_BIN_EXE_cake"))
        .current_dir(&w.work)
        .env("XDG_STATE_HOME", NO_STATE)
        .env("CAKE_GH", &gh)
        .env("CAKE_TARGETS", w.root.join("elsewhere.toml"))
        .args(["watch", "--targets", t.to_str().unwrap(), "--state"])
        .arg(w.root.join("state"))
        .arg("--json")
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v[0]["state"], "served", "{v}");
    let seen = std::fs::read_to_string(&seen).unwrap();
    let t = t.canonicalize().unwrap();
    let lines: Vec<&str> = seen.lines().collect();
    assert!(lines.contains(&t.to_str().unwrap()), "{seen}");
    assert_eq!(
        lines.iter().filter(|l| l.ends_with("elsewhere.toml")).count(),
        1,
        "{seen}"
    );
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

/// The pass reads the wip's head from a ref only its own fetch writes (`refs/cake/watch/<wip>`),
/// and reports that commit: origin's wip, whatever FETCH_HEAD in the shared clone says by then.
/// (The race itself, another fetch between this one and the read, is not staged here; this pins
/// where the head comes from.)
#[test]
fn the_head_a_pass_reports_is_the_ref_its_own_fetch_wrote() {
    let w = world();
    let on_origin = git(&w.origin, &["rev-parse", "refs/heads/wip/x"]);
    let v = watch(&w, &targets(&w, "o/r", false));
    assert_eq!(v[0]["state"], "no-plan", "{v}");
    assert_eq!(v[0]["head"], on_origin.trim(), "{v}");
    assert_eq!(git(&w.work, &["rev-parse", "refs/cake/watch/wip/x"]).trim(), on_origin.trim());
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
        .env("XDG_STATE_HOME", NO_STATE)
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
        .env("XDG_STATE_HOME", NO_STATE)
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

/// The clone's wip/x stood past origin's (a new commit on a.txt, which the plan still cuts), with
/// origin's commit kept on a backup branch as `cake stand --apply` keeps it. Origin's commit and
/// the stood one.
fn stood(w: &World) -> (String, String) {
    let was = git_clean(&w.work, &["rev-parse", "refs/remotes/origin/wip/x"]);
    git_clean(&w.work, &["branch", "backup/wip-t", &was]);
    std::fs::write(w.work.join("a.txt"), "a\nA\nAA\n").unwrap();
    git_clean(&w.work, &["commit", "-qam", "wip: stood"]);
    (was, git_clean(&w.work, &["rev-parse", "wip/x"]))
}

/// `git`, with no global or system config read (the clone's own config only), as stand_push.rs
/// runs it: a hook path, a signing key or a push default from the machine changes nothing here.
fn git_clean(d: &Path, a: &[&str]) -> String {
    let o = Command::new("git")
        .arg("-C")
        .arg(d)
        .args(a)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "{a:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8(o.stdout).unwrap().trim().to_string()
}

/// Someone else's commit on origin's wip, on top of `was` with the same tree (so the plan still
/// cuts it), made in origin itself after the stand: the clone has not fetched it.
fn pushed_by_someone_else(w: &World, was: &str) -> String {
    let tree = git_clean(&w.origin, &["rev-parse", &format!("{was}^{{tree}}")]);
    let theirs = Command::new("git")
        .arg("--git-dir")
        .arg(&w.origin)
        .args(["commit-tree", &tree, "-p", was, "-m", "theirs"])
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .envs([
            ("GIT_AUTHOR_NAME", "s"),
            ("GIT_AUTHOR_EMAIL", "s@s"),
            ("GIT_COMMITTER_NAME", "s"),
            ("GIT_COMMITTER_EMAIL", "s@s"),
        ])
        .output()
        .unwrap();
    assert!(theirs.status.success(), "{}", String::from_utf8_lossy(&theirs.stderr));
    let theirs = String::from_utf8(theirs.stdout).unwrap().trim().to_string();
    git_clean(&w.origin, &["update-ref", "refs/heads/wip/x", &theirs, was]);
    theirs
}

/// The targets file, with `push_wip = true` on its wip.
fn opted_in(w: &World, repo: &str) -> PathBuf {
    let t = targets(w, repo, true);
    let text = std::fs::read_to_string(&t).unwrap();
    std::fs::write(&t, format!("{text}push_wip = true\n")).unwrap();
    t
}

#[test]
fn an_opted_in_wip_is_pushed_with_a_lease_first_and_the_pushed_head_is_served() {
    let w = world();
    let (was, stood) = stood(&w);
    // git's pre-push hook gets each update as "<local ref> <local oid> <remote ref> <remote oid>"
    let log = w.root.join("pre-push.log");
    script(
        &w.work.join(".git/hooks/pre-push"),
        &format!("#!/bin/sh\ncat >> '{}'\nexit 0\n", log.display()),
    );
    let v = watch(&w, &opted_in(&w, "o/r"));
    let sent = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(
        sent.lines()
            .any(|l| l.ends_with(&format!("{stood} refs/heads/wip/x {was}"))),
        "the wip went as the stood commit, over origin's commit: {sent}"
    );
    assert_eq!(v[0]["state"], "served", "{v}");
    assert_eq!(v[0]["head"], stood.as_str(), "{v}");
    let detail = v[0]["detail"].as_str().unwrap();
    // the push as git ran it: a lease on origin's commit, the exact stood commit, one branch
    assert!(
        detail.starts_with(&format!(
            "pushed the wip {was} -> {stood} (lease on it; kept on backup/wip-t): git -c core.fsmonitor=false push -q --force-with-lease=refs/heads/wip/x:{was} --no-recurse-submodules --no-follow-tags -- origin {stood}:refs/heads/wip/x;"
        )),
        "{v}"
    );
    assert_eq!(git(&w.origin, &["rev-parse", "wip/x"]), stood);
    // the backup stays
    assert_eq!(git(&w.work, &["rev-parse", "backup/wip-t"]), was);
    assert!(calls(&w).contains("-X POST repos/o/r/pulls"), "{}", calls(&w));
}

#[test]
fn without_push_wip_watch_pushes_no_wip_and_serves_what_origin_holds() {
    let w = world();
    let (was, _) = stood(&w);
    let v = watch(&w, &targets(&w, "o/r", true));
    assert_eq!(v[0]["state"], "served", "{v}");
    assert_eq!(v[0]["head"], was.as_str(), "{v}");
    assert_eq!(git(&w.origin, &["rev-parse", "wip/x"]), was);
}

#[test]
fn an_opted_in_wip_whose_origin_moved_after_the_stand_skips_the_push_and_serves_origin() {
    let w = world();
    let (was, stood) = stood(&w);
    // someone else pushes to origin's wip after the stand; the clone has not fetched it
    let theirs = pushed_by_someone_else(&w, &was);
    let t = opted_in(&w, "o/r");
    let v = watch(&w, &t);
    assert_eq!(v[0]["state"], "served", "{v}");
    assert_eq!(v[0]["head"], theirs.as_str(), "origin's head is served: {v}");
    let detail = v[0]["detail"].as_str().unwrap();
    assert!(detail.starts_with("push_wip skipped, nothing pushed:"), "{v}");
    assert!(detail.contains("someone pushed after the stand"), "{v}");
    assert_eq!(git(&w.origin, &["rev-parse", "wip/x"]), theirs);
    assert!(calls(&w).contains("-X POST repos/o/r/pulls"), "{}", calls(&w));
    // the next pass: the clone has fetched theirs now, and still pushes nothing over it
    let v = watch(&w, &t);
    assert_eq!(v[0]["head"], theirs.as_str(), "{v}");
    assert_ne!(v[0]["state"], "failed", "{v}");
    let detail = v[0]["detail"].as_str().unwrap();
    assert!(detail.starts_with("push_wip skipped, nothing pushed:"), "{v}");
    assert!(detail.contains("kept on no backup/wip-* branch"), "{v}");
    assert_eq!(git(&w.origin, &["rev-parse", "wip/x"]), theirs);
    // the clone's stood wip and its backup are untouched
    assert_eq!(git_clean(&w.work, &["rev-parse", "wip/x"]), stood);
    assert_eq!(git_clean(&w.work, &["rev-parse", "backup/wip-t"]), was);
}

#[test]
fn a_pass_that_fails_after_the_push_says_origin_already_moved() {
    let w = world();
    let (was, stood) = stood(&w);
    // a plan whose trunk origin does not have: the pass fails at its fetch, after the push
    let t = targets_with(&w, "o/r", Some(&PLAN.replace("trunk='main'", "trunk='nope'")));
    let text = std::fs::read_to_string(&t).unwrap();
    std::fs::write(&t, format!("{text}push_wip = true\n")).unwrap();
    let v = watch(&w, &t);
    assert_eq!(v[0]["state"], "failed", "{v}");
    let detail = v[0]["detail"].as_str().unwrap();
    assert!(
        detail.contains(&format!(
            "origin's wip/x was already moved from {was} to {stood} by this pass's push_wip"
        )),
        "{v}"
    );
    assert_eq!(git(&w.origin, &["rev-parse", "wip/x"]), stood);
}

#[test]
fn an_opted_in_wip_with_no_backup_or_on_a_trunk_is_not_pushed() {
    // no backup keeps origin's commit
    let w = world();
    let (was, _) = stood(&w);
    git(&w.work, &["branch", "-D", "backup/wip-t"]);
    let v = watch(&w, &opted_in(&w, "o/r"));
    assert_eq!(v[0]["state"], "failed", "{v}");
    assert!(v[0]["detail"].as_str().unwrap().contains("kept on no backup/wip-* branch"), "{v}");
    assert_eq!(git(&w.origin, &["rev-parse", "wip/x"]), was);
    assert!(!calls(&w).contains("-X POST"), "{}", calls(&w));
    // the clone's origin/HEAD names the wip: it is a trunk here, and is never pushed
    let w = world();
    let (was, _) = stood(&w);
    git(
        &w.work,
        &["symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/wip/x"],
    );
    let v = watch(&w, &opted_in(&w, "o/r"));
    assert_eq!(v[0]["state"], "failed", "{v}");
    assert!(v[0]["detail"].as_str().unwrap().contains("is a trunk"), "{v}");
    assert_eq!(git(&w.origin, &["rev-parse", "wip/x"]), was);
    assert!(!calls(&w).contains("-X POST"), "{}", calls(&w));
}

#[test]
fn an_opted_in_empathic_wip_is_neither_pushed_nor_watched() {
    let w = world();
    let (was, _) = stood(&w);
    let v = watch(&w, &opted_in(&w, "empathic/toolpath"));
    assert_eq!(v[0]["state"], "failed", "{v}");
    assert!(v[0]["detail"].as_str().unwrap().contains("never watched"), "{v}");
    assert_eq!(git(&w.origin, &["rev-parse", "wip/x"]), was);
    assert!(calls(&w).is_empty(), "{}", calls(&w));
}

/// `cake` in the world's clone, with the world's stand-in gh.
fn cake_in(w: &World, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_cake"))
        .current_dir(&w.work)
        .env("XDG_STATE_HOME", NO_STATE)
        .env("CAKE_GH", &w.gh)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args(args)
        .output()
        .unwrap()
}

/// The stand events `cake watch` wrote, oldest first.
fn events(w: &World) -> Vec<serde_json::Value> {
    std::fs::read_to_string(w.root.join("state/stand-events.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

/// The plan in a file outside the tree, for `--plan`.
fn plan_file(w: &World) -> String {
    let p = w.root.join("plan.toml");
    std::fs::write(&p, PLAN).unwrap();
    p.to_string_lossy().to_string()
}

/// Stand is required: a cake stood on origin's main bakes; once main moves on origin, `bake`
/// refuses it, names origin's new tip and the fix (`cake stand`), and writes no slice branch.
#[test]
fn bake_refuses_a_cake_not_stood_on_the_moved_upstream_base() {
    let w = world();
    let plan = plan_file(&w);
    let o = cake_in(&w, &["bake", "--plan", &plan, "--wip", "wip/x"]);
    assert!(o.status.success(), "a stood cake bakes: {}", String::from_utf8_lossy(&o.stderr));
    let tip = move_main(&w, "d.txt", "d\n");
    let o = cake_in(&w, &["bake", "--apply", "--plan", &plan, "--wip", "wip/x"]);
    assert!(!o.status.success());
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("not stood on the current upstream base"), "{err}");
    assert!(err.contains(&tip), "names origin's tip: {err}");
    assert!(err.contains("cake stand --wip wip/x --onto origin/main"), "names the fix: {err}");
    assert!(err.contains("nothing was baked"), "{err}");
    assert_eq!(git(&w.work, &["for-each-ref", "refs/heads/stack"]), "", "no slice branch");
}

/// The same at `serve pr`: refused before GitHub is read or sent anything.
#[test]
fn serve_pr_refuses_a_cake_not_stood_on_the_moved_upstream_base() {
    let w = world();
    let plan = plan_file(&w);
    let tip = move_main(&w, "d.txt", "d\n");
    let o = cake_in(
        &w,
        &["serve", "pr", "--github-repo", "o/r", "--github", "gh", "--plan", &plan, "--wip", "wip/x"],
    );
    assert!(!o.status.success());
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("not stood on the current upstream base"), "{err}");
    assert!(err.contains(&tip) && err.contains("nothing was sent"), "{err}");
    assert_eq!(calls(&w), "", "no GitHub call was made");
}

/// The watcher: main moves once on origin; the next pass re-stands the wip on it, records the new
/// base and says so in one event. Passes after it see the same base and stand nothing again: no
/// second stand, no second event, origin's wip and the clone's backups stay as they are.
#[test]
fn one_upstream_move_is_stood_once_and_said_once() {
    let w = world();
    let t = standing(&w, "o/r", "stand = true\n");
    assert_eq!(watch(&w, &t)[0]["state"], "served");
    assert!(events(&w).is_empty(), "nothing moved, nothing said");
    let main = move_main(&w, "d.txt", "d\n");
    let v = watch(&w, &t);
    assert_eq!(v[0]["stand"]["state"], "stood-and-pushed", "{v}");
    assert_eq!(v[0]["stand"]["base"], main.as_str(), "{v}");
    assert_eq!(record(&w)["base"], main.as_str());
    let e = events(&w);
    assert_eq!(e.len(), 1, "{e:?}");
    assert_eq!(e[0]["type"], "cake.stand.stood", "{e:?}");
    assert_eq!(e[0]["subject"], "o/r#wip/x", "{e:?}");
    assert_eq!(e[0]["data"]["base"], main.as_str(), "{e:?}");
    let stood = git(&w.origin, &["rev-parse", "wip/x"]);
    let backups = git(&w.work, &["for-each-ref", "refs/heads/backup"]);
    for _ in 0..2 {
        let v = watch(&w, &t);
        assert_eq!(v[0]["stand"]["state"], "not-behind", "{v}");
        assert_eq!(v[0]["stand"]["base"], main.as_str(), "{v}");
    }
    assert_eq!(events(&w).len(), 1, "one move, one event");
    assert_eq!(git(&w.origin, &["rev-parse", "wip/x"]), stood);
    assert_eq!(git(&w.work, &["for-each-ref", "refs/heads/backup"]), backups, "no second stand");
}

/// A move that conflicts: the pass stops, moves nothing in the clone or on origin, and says so in
/// one event naming the file and the slice of the cake that changes it. The next pass, on the same
/// base, does not try again and says nothing more.
#[test]
fn a_conflicting_move_stops_and_is_said_once_with_its_slice_and_file() {
    let w = world();
    let t = standing(&w, "o/r", "stand = true\n");
    assert_eq!(watch(&w, &t)[0]["state"], "served");
    let (origin_wip, local_wip) = (
        git(&w.origin, &["rev-parse", "wip/x"]),
        git(&w.work, &["rev-parse", "wip/x"]),
    );
    let main = move_main(&w, "a.txt", "a\nM\n");
    let v = watch(&w, &t);
    assert_eq!(v[0]["stand"]["state"], "left-untouched", "{v}");
    let want = serde_json::json!([{"file": "a.txt", "slices": ["one"]}]);
    assert_eq!(v[0]["stand"]["conflicts"], want, "{v}");
    let e = events(&w);
    assert_eq!(e.len(), 1, "{e:?}");
    assert_eq!(e[0]["type"], "cake.stand.conflict", "{e:?}");
    assert_eq!(e[0]["data"]["base"], main.as_str(), "{e:?}");
    assert_eq!(e[0]["data"]["conflicts"], want, "{e:?}");
    for _ in 0..2 {
        let v = watch(&w, &t);
        assert_eq!(v[0]["stand"]["state"], "left-untouched", "{v}");
    }
    assert_eq!(events(&w).len(), 1, "told once");
    assert_eq!(git(&w.origin, &["rev-parse", "wip/x"]), origin_wip);
    assert_eq!(git(&w.work, &["rev-parse", "wip/x"]), local_wip);
    assert_eq!(git(&w.work, &["for-each-ref", "refs/heads/backup"]), "", "no stand was made");
}

/// Empathic: the watcher stands the wip in its clone and its push waits for the signed order. The
/// next pass, on the same main and the same origin wip, does not stand it again and says nothing
/// more: one move, one stand, one event, and origin is never written.
#[test]
fn an_empathic_stand_waiting_for_the_signature_is_not_stood_again() {
    let w = world();
    let t = standing(&w, "empathic/r", "stand = true\n");
    let main = move_main(&w, "d.txt", "d\n");
    let before = heads(&w);
    let v = watch(&w, &t);
    assert_eq!(v[0]["stand"]["state"], "stood-push-waits-signature", "{v}");
    assert_eq!(v[0]["stand"]["base"], main.as_str(), "{v}");
    let e = events(&w);
    assert_eq!(e.len(), 1, "{e:?}");
    assert_eq!(e[0]["type"], "cake.stand.stood", "{e:?}");
    let stood = git(&w.work, &["rev-parse", "wip/x"]);
    let backups = git(&w.work, &["for-each-ref", "refs/heads/backup"]);
    for _ in 0..2 {
        let v = watch(&w, &t);
        assert_eq!(v[0]["stand"]["state"], "stood-push-waits-signature", "{v}");
    }
    assert_eq!(events(&w).len(), 1, "told once");
    assert_eq!(git(&w.work, &["rev-parse", "wip/x"]), stood);
    assert_eq!(git(&w.work, &["for-each-ref", "refs/heads/backup"]), backups, "no second stand");
    assert_eq!(heads(&w), before, "origin is never written");
}
