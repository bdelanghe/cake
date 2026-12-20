//! `cake queue drain`, offline. Every test builds a throwaway bare `origin.git`, a `work` clone
//! of it, a queue made by `cake queue init`, and a stand-in gh (`CAKE_GH`) that answers the
//! repository read. The sealed push goes to origin (`CAKE_LAND_REMOTE`). The order, the log
//! and the folders the pins are read from are files and folders of the same temp dir.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const ENV: [(&str, &str); 6] = [
    ("GIT_AUTHOR_NAME", "t"),
    ("GIT_AUTHOR_EMAIL", "t@example.com"),
    ("GIT_COMMITTER_NAME", "t"),
    ("GIT_COMMITTER_EMAIL", "t@example.com"),
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ("GIT_CONFIG_NOSYSTEM", "1"),
];

const GH: &str = r#"#!/bin/sh
case "$*" in
*'GET repos/o/r -i'*) cat > /dev/null; printf 'HTTP/2.0 200 OK\n\n{"default_branch":"main","full_name":"o/r"}' ;;
*) cat > /dev/null; printf 'HTTP/2.0 404 Not Found\n\n{}' ;;
esac
"#;

fn git(d: &Path, a: &[&str]) -> String {
    let o = Command::new("git").arg("-C").arg(d).args(a).envs(ENV).output().unwrap();
    assert!(o.status.success(), "{a:?}: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

fn commit(d: &Path, f: &str, text: &str) -> String {
    std::fs::write(d.join(f), text).unwrap();
    git(d, &["add", f]);
    git(d, &["commit", "-q", "-m", f]);
    git(d, &["rev-parse", "HEAD"])
}

/// Write an executable script, then run it once until it is no longer busy being written
/// (ETXTBSY), as tests/pr_push.rs does.
fn script(path: &Path, text: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    for _ in 0..200 {
        match Command::new(path).output() {
            Err(e) if e.raw_os_error() == Some(26) => {
                std::thread::sleep(std::time::Duration::from_millis(10))
            }
            _ => break,
        }
    }
}

fn text(o: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

struct W {
    t: tempfile::TempDir,
    origin: PathBuf,
    work: PathBuf,
    queue: PathBuf,
    order: PathBuf,
    log: PathBuf,
    intents: PathBuf,
    verdicts: PathBuf,
}

/// origin: main = one commit. `work`: a clone on `bump`, one commit on main, not pushed. An
/// empty queue. No order file yet. Nothing pins anything.
fn world() -> W {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().to_path_buf();
    let w = W {
        t,
        origin: root.join("origin.git"),
        work: root.join("work"),
        queue: root.join("queue.git"),
        order: root.join("land-order.txt"),
        log: root.join("log"),
        intents: root.join("intents"),
        verdicts: root.join("verdicts"),
    };
    for d in ["home", "state", "log", "intents/pending", "intents/approved", "verdicts"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    git(&root, &["init", "-q", "--bare", "-b", "main", s(&w.origin)]);
    git(&root, &["init", "-q", "-b", "main", s(&w.work)]);
    git(&w.work, &["remote", "add", "origin", s(&w.origin)]);
    commit(&w.work, "flake.lock", "old\n");
    git(&w.work, &["push", "-q", "origin", "main"]);
    git(&w.work, &["checkout", "-q", "-b", "bump"]);
    commit(&w.work, "flake.lock", "new\n");
    script(&root.join("gh"), GH);
    let o = w.cake(&["queue", "init", "--dir", s(&w.queue)]);
    assert!(o.status.success(), "{}", text(&o));
    w
}

impl W {
    fn cake(&self, a: &[&str]) -> Output {
        let root = self.t.path();
        Command::new(env!("CARGO_BIN_EXE_cake"))
            .current_dir(root)
            .args(a)
            .env("HOME", root.join("home"))
            .env("XDG_STATE_HOME", root.join("state"))
            .env("CHITIN_TITLE", "work-cake")
            .env("CAKE_GH", root.join("gh"))
            .env("CAKE_LAND_REMOTE", &self.origin)
            .envs(ENV)
            .output()
            .unwrap()
    }

    /// The lane `cake` queues `work`'s HEAD for the branch `topic`.
    fn enqueue(&self, topic: &str) {
        let o = self.cake(&[
            "queue", "push", "--repo", s(&self.work), "--to", s(&self.queue), "--lane", "cake",
            "--topic", topic, "--apply",
        ]);
        assert!(o.status.success(), "{}", text(&o));
    }

    fn drain(&self, more: &[&str]) -> Output {
        self.drain_reading(&self.verdicts, more)
    }

    /// The drain, with the Codex verdicts read from `verdicts`.
    fn drain_reading(&self, verdicts: &Path, more: &[&str]) -> Output {
        let mut a = vec![
            "queue", "drain", "--repo", s(&self.work), "--from", s(&self.queue),
            "--github-repo", "o/r", "--order", s(&self.order), "--log", s(&self.log),
            "--intents", s(&self.intents), "--verdicts", s(verdicts),
        ];
        a.extend_from_slice(more);
        self.cake(&a)
    }

    fn origin_has(&self, b: &str) -> Option<String> {
        let o = git(&self.origin, &["for-each-ref", "--format=%(objectname)", &format!("refs/heads/{b}")]);
        (!o.is_empty()).then_some(o)
    }

    /// The drain's own log: what it says it did, one activity a line.
    fn logged(&self) -> Vec<String> {
        let file = self.log.join("queue.jsonl");
        let Ok(text) = std::fs::read_to_string(file) else {
            return Vec::new();
        };
        text.lines()
            .map(|l| {
                let v: serde_json::Value = serde_json::from_str(l).unwrap();
                v["activity"].as_str().unwrap().to_string()
            })
            .collect()
    }
}

#[test]
fn no_order_pushes_nothing_and_a_dry_run_sends_nothing() {
    let w = world();
    w.enqueue("bump");
    // the order is not there: nothing is pushed, with or without --apply
    let o = w.drain(&["--apply"]);
    assert!(!o.status.success(), "{}", text(&o));
    assert!(text(&o).contains("without an order nothing is pushed"), "{}", text(&o));
    assert_eq!(w.origin_has("bump"), None);
    // an order that names it, and no --apply: the plain push is said and not sent
    std::fs::write(&w.order, "# the land queue's order\ncake/bump\n").unwrap();
    let o = w.drain(&[]);
    assert!(o.status.success(), "{}", text(&o));
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(out.contains("cake/bump: would send"), "{out}");
    assert!(out.contains("refs/heads/bump"), "{out}");
    assert!(!out.contains("force") && !out.contains("lease") && !out.contains("+refs/"), "{out}");
    assert!(out.trim_end().ends_with("dry run. To act: add --apply"), "{out}");
    assert_eq!(w.origin_has("bump"), None);
    assert!(w.logged().is_empty());
    // a queued ref the order does not name is not pushed
    std::fs::write(&w.order, "cake/other\n").unwrap();
    let o = w.drain(&["--apply"]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(text(&o).contains("cake/other: absent"), "{}", text(&o));
    assert_eq!(w.origin_has("bump"), None);
}

#[test]
fn a_new_branch_and_a_fast_forward_are_pushed_plainly_in_order() {
    let w = world();
    let first = git(&w.work, &["rev-parse", "HEAD"]);
    w.enqueue("bump");
    std::fs::write(&w.order, "cake/bump\n").unwrap();
    let o = w.drain(&["--apply"]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(text(&o).contains(&format!("cake/bump: pushed {first} to bump")), "{}", text(&o));
    assert_eq!(w.origin_has("bump"), Some(first.clone()));
    assert_eq!(w.logged(), ["pushed"]);
    // again: origin holds it, nothing is sent and nothing is logged
    let o = w.drain(&["--apply"]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(text(&o).contains("cake/bump: current"), "{}", text(&o));
    assert_eq!(w.logged(), ["pushed"]);
    // the lane builds on it and queues again: a fast-forward, pushed
    let second = commit(&w.work, "flake.lock", "newer\n");
    w.enqueue("bump");
    let o = w.drain(&["--apply", "--json"]);
    assert!(o.status.success(), "{}", text(&o));
    let rows: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(rows[0]["sent"], true, "{rows}");
    assert_eq!(rows[0]["head"], second.as_str(), "{rows}");
    assert_eq!(rows[0]["there"], first.as_str(), "{rows}");
    assert_eq!(w.origin_has("bump"), Some(second));
    assert_eq!(w.logged(), ["pushed", "pushed"]);
}

#[test]
fn a_pinned_head_on_origin_is_held_for_the_lander() {
    let w = world();
    let first = git(&w.work, &["rev-parse", "HEAD"]);
    w.enqueue("bump");
    std::fs::write(&w.order, "cake/bump\n").unwrap();
    assert!(w.drain(&["--apply"]).status.success());
    let second = commit(&w.work, "flake.lock", "newer\n");
    w.enqueue("bump");
    // a Codex verdict names origin's head: the drain does not move it, though it is a fast-forward
    let verdict = w.verdicts.join(format!("codex-verdict-r1-{}.md", &first[..7]));
    std::fs::write(&verdict, format!("VERDICT: PASS\n\nhead {first}\n")).unwrap();
    let o = w.drain(&["--apply"]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(text(&o).contains("cake/bump: held"), "{}", text(&o));
    assert!(text(&o).contains("only the lander moves it"), "{}", text(&o));
    assert_eq!(w.origin_has("bump"), Some(first.clone()));
    assert_eq!(w.logged(), ["pushed", "held"]);
    // a pending intent names it instead: held the same way
    std::fs::remove_file(&verdict).unwrap();
    let intent = w.intents.join("pending/land.json");
    std::fs::write(&intent, format!("{{\"head\":\"{first}\"}}")).unwrap();
    let o = w.drain(&["--apply"]);
    assert!(text(&o).contains("cake/bump: held"), "{}", text(&o));
    assert_eq!(w.origin_has("bump"), Some(first.clone()));
    // a folder of pins that cannot be read is an error, never "not pinned"
    std::fs::remove_file(&intent).unwrap();
    let o = w.drain_reading(&w.t.path().join("no-such-folder"), &["--apply"]);
    assert_eq!(w.origin_has("bump"), Some(first.clone()));
    assert!(!o.status.success(), "{}", text(&o));
    // nothing pins it now: pushed
    let o = w.drain(&["--apply"]);
    assert!(o.status.success(), "{}", text(&o));
    assert_eq!(w.origin_has("bump"), Some(second));
}

#[test]
fn a_head_that_is_no_fast_forward_is_refused_back_and_never_forced() {
    let w = world();
    w.enqueue("bump");
    // origin's bump is another commit, which the queued head does not hold
    git(&w.work, &["checkout", "-q", "-b", "elsewhere", "main"]);
    let other = commit(&w.work, "other.txt", "other\n");
    git(&w.work, &["push", "-q", "origin", "elsewhere:bump"]);
    std::fs::write(&w.order, "cake/bump\n").unwrap();
    let o = w.drain(&["--apply"]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(text(&o).contains("cake/bump: refused"), "{}", text(&o));
    assert!(text(&o).contains("nothing is forced"), "{}", text(&o));
    assert_eq!(w.origin_has("bump"), Some(other));
    assert_eq!(w.logged(), ["refused"]);
}

#[test]
fn github_as_the_queue_a_place_with_no_mark_and_a_doubled_branch_are_errors() {
    let w = world();
    w.enqueue("bump");
    std::fs::write(&w.order, "cake/bump\n").unwrap();
    // origin is no queue: it has no mark
    let o = w.cake(&[
        "queue", "drain", "--repo", s(&w.work), "--from", s(&w.origin), "--github-repo", "o/r",
        "--order", s(&w.order), "--log", s(&w.log), "--intents", s(&w.intents), "--verdicts",
        s(&w.verdicts), "--apply",
    ]);
    assert!(!o.status.success(), "{}", text(&o));
    assert!(text(&o).contains("is not a cake queue"), "{}", text(&o));
    // GitHub is never the queue
    let o = w.cake(&[
        "queue", "drain", "--repo", s(&w.work), "--from", "https://github.com/o/r.git",
        "--github-repo", "o/r", "--order", s(&w.order), "--log", s(&w.log), "--apply",
    ]);
    assert!(!o.status.success(), "{}", text(&o));
    assert!(text(&o).contains("is GitHub, not a queue"), "{}", text(&o));
    // two lanes for one branch
    std::fs::write(&w.order, "cake/bump\nhome/bump\n").unwrap();
    let o = w.drain(&["--apply"]);
    assert!(!o.status.success(), "{}", text(&o));
    assert!(text(&o).contains("for two lanes"), "{}", text(&o));
    assert_eq!(w.origin_has("bump"), None);
}
