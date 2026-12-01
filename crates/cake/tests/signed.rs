//! `cake signed-serve` end to end, offline: a stand-in chitin (the inbox, say, ack), a stand-in gh
//! that answers from a local bare "origin", and a real git push to it.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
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
    work: std::path::PathBuf,
    origin: std::path::PathBuf,
    state: std::path::PathBuf,
    targets: std::path::PathBuf,
    gh: std::path::PathBuf,
    chitin: std::path::PathBuf,
    log: std::path::PathBuf,
}

fn world() -> World {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().to_path_buf();
    let work = root.join("work");
    let origin = root.join("origin.git");
    std::fs::create_dir_all(&work).unwrap();
    git(&work, &["init", "-q", "-b", "main"]);
    git(&work, &["config", "user.email", "t@t"]);
    git(&work, &["config", "user.name", "t"]);
    std::fs::write(work.join("a.txt"), "a\n").unwrap();
    git(&work, &["add", "-A"]);
    git(&work, &["commit", "-qm", "base"]);
    git(&work, &["checkout", "-qb", "wip"]);
    std::fs::write(work.join("a.txt"), "a\nA\n").unwrap();
    std::fs::write(work.join("b.txt"), "b\n").unwrap();
    git(&work, &["add", "-A"]);
    git(&work, &["commit", "-qm", "wip: all"]);
    let wip = git(&work, &["rev-parse", "wip"]);
    git(&root, &["init", "-q", "--bare", origin.to_str().unwrap()]);
    git(
        &work,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    git(&work, &["push", "-q", "origin", "main"]);
    let plan = root.join("plan.toml");
    std::fs::write(
        &plan,
        "[meta]\nbase='main'\n[[slice]]\nid='pr/1'\ntitle='one'\noutcome='A is longer'\ntake=['a.txt']\n[[slice]]\nid='pr/2'\ntitle='two'\ntake=['b.txt']\n[fridge]\ntake=[]\n",
    )
    .unwrap();
    let targets = root.join("targets.toml");
    std::fs::write(
        &targets,
        format!(
            "[[target]]\nrepo = 'o/r'\nclone = '{}'\nplan = '{}'\nwip = '{wip}'\n",
            work.display(),
            plan.display()
        ),
    )
    .unwrap();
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
             *-X\\ GET*) printf 'HTTP/2.0 200 OK\\n\\n[]' ;;\n\
             *) printf 'HTTP/2.0 201 Created\\n\\n{{\"number\":7}}' ;;\n\
             esac\n",
            log = log.display(),
            origin = origin.display()
        ),
    );
    let state = root.join("state");
    let chitin = root.join("chitin");
    script(
        &chitin,
        &format!(
            "#!/bin/sh\necho \"chitin $*\" >> '{log}'\ncase \"$1\" in\n inbox) cat '{inbox}' 2>/dev/null ;;\nesac\n",
            log = log.display(),
            inbox = root.join("inbox.jsonl").display()
        ),
    );
    World {
        _d: d,
        work,
        origin,
        state,
        targets,
        gh,
        chitin,
        log,
    }
}

fn cake(w: &World, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_cake"))
        .current_dir(&w.work)
        .env("CAKE_GITHUB_API", common::bridge(&w.gh))
        .env("CAKE_CHITIN", &w.chitin)
        .args(args)
        .output()
        .unwrap()
}

fn plan_sha(w: &World) -> String {
    let t = std::fs::read_to_string(&w.targets).unwrap();
    let field = |k: &str| {
        t.lines()
            .find(|l| l.starts_with(k))
            .unwrap()
            .split('\'')
            .nth(1)
            .unwrap()
            .to_string()
    };
    let o = cake(
        w,
        &[
            "serve",
            "pr",
            "--github-repo",
            "o/r",
            "--update",
            "--github",
            "gh",
            "--plan",
            &field("plan"),
            "--wip",
            &field("wip"),
            "--only",
            "pr/1",
            "--dry-run",
            "--json",
        ],
    );
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    v["plan_sha256"].as_str().unwrap().to_string()
}

fn inbox(w: &World, lines: &[serde_json::Value]) {
    let root = w.state.parent().unwrap();
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    std::fs::write(root.join("inbox.jsonl"), text).unwrap();
}

fn serve(w: &World) {
    let o = cake(
        w,
        &[
            "signed-serve",
            "--targets",
            w.targets.to_str().unwrap(),
            "--state",
            w.state.to_str().unwrap(),
        ],
    );
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
}

#[test]
fn bobbys_signed_order_bakes_pushes_serves_and_replies_with_the_link() {
    let w = world();
    let sha = plan_sha(&w);
    inbox(
        &w,
        &[
            serde_json::json!({"msg_id": "m1", "from": "someone", "text": format!("cake serve o/r pr/1 plan {sha}")}),
            serde_json::json!({"msg_id": "m2", "from": "bobby", "text": format!("cake serve o/r pr/1 plan {sha}")}),
        ],
    );
    serve(&w);
    let calls = std::fs::read_to_string(&w.log).unwrap();
    // pushed: the baked pr/1 branch is on origin, and only it
    let pushed = git(
        &w.origin,
        &["for-each-ref", "--format=%(refname)", "refs/heads/cake"],
    );
    assert_eq!(pushed, "refs/heads/cake/pr/1", "{calls}");
    // served: one create, titled from the plan
    assert_eq!(
        calls.matches("gh api -X POST repos/o/r/pulls").count(),
        1,
        "{calls}"
    );
    // replied to bobby with the link, and acked both messages; nothing answered to `someone`
    assert!(
        calls.contains(
            "chitin say --as cake-serve bobby pr/1: served https://github.com/o/r/pull/7"
        ),
        "{calls}"
    );
    assert!(calls.contains("chitin ack m1 done") && calls.contains("chitin ack m2 done"));
    assert!(!calls.contains("say --as cake-serve someone"));
    // a second run answers nothing again
    let before = calls.len();
    serve(&w);
    let after = std::fs::read_to_string(&w.log).unwrap();
    assert!(!after[before..].contains("chitin say"), "{after}");
}

#[test]
fn a_plan_that_changed_since_the_signature_sends_nothing() {
    let w = world();
    let stale = "0".repeat(64);
    inbox(
        &w,
        &[
            serde_json::json!({"msg_id": "m1", "from": "bobby", "text": format!("cake serve o/r pr/1 plan {stale}")}),
            serde_json::json!({"msg_id": "m2", "from": "bobby", "text": "please send everything"}),
            serde_json::json!({"msg_id": "m3", "from": "bobby", "text": format!("cake serve x/y pr/1 plan {}", plan_sha(&w))}),
        ],
    );
    serve(&w);
    let calls = std::fs::read_to_string(&w.log).unwrap();
    assert!(!calls.contains("-X POST"), "{calls}");
    assert!(git(&w.origin, &["for-each-ref", "refs/heads/cake"]).is_empty());
    assert!(
        calls.contains("the plan changed since it was approved"),
        "{calls}"
    );
    assert!(calls.contains("not an order"), "{calls}");
    assert!(calls.contains("x/y: not a cake-serve target"), "{calls}");
}

fn orders(w: &World, extra: &[&str]) -> std::process::Output {
    let mut a = vec!["signed-orders", "--targets", w.targets.to_str().unwrap()];
    a.extend(extra);
    cake(w, &a)
}

#[test]
fn signed_orders_prints_the_lines_to_queue_with_the_hash_signed_serve_checks() {
    let w = world();
    let o = orders(&w, &[]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let out = String::from_utf8(o.stdout).unwrap();
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 2, "{out}");
    let sha1 = plan_sha(&w);
    assert_eq!(lines[0], format!("cake serve o/r pr/1 plan {sha1}"));
    assert!(lines[1].starts_with("cake serve o/r pr/2 plan "), "{out}");
    // the hash is per slice: it is not the whole-plan dry run's, and the slices differ
    assert_ne!(lines[0], lines[1].replace("pr/2", "pr/1"));
    let t = std::fs::read_to_string(&w.targets).unwrap();
    let field = |k: &str| {
        t.lines()
            .find(|l| l.starts_with(k))
            .unwrap()
            .split('\'')
            .nth(1)
            .unwrap()
            .to_string()
    };
    let whole = cake(
        &w,
        &[
            "serve", "pr", "--github-repo", "o/r", "--update", "--github", "gh", "--plan",
            &field("plan"), "--wip", &field("wip"), "--dry-run", "--json",
        ],
    );
    let whole: serde_json::Value = serde_json::from_slice(&whole.stdout).unwrap();
    assert!(!out.contains(whole["plan_sha256"].as_str().unwrap()), "{out}");
    // --slice narrows it
    let one = orders(&w, &["--slice", "pr/1"]);
    assert_eq!(String::from_utf8(one.stdout).unwrap().trim(), lines[0]);
    // and a printed line is accepted as it stands, and the reply names the hash it computed
    inbox(
        &w,
        &[serde_json::json!({"msg_id": "m1", "from": "bobby", "text": lines[0]})],
    );
    serve(&w);
    let calls = std::fs::read_to_string(&w.log).unwrap();
    assert!(
        calls.contains(&format!(
            "chitin say --as cake-serve bobby pr/1: served https://github.com/o/r/pull/7 (plan sha256 {sha1})"
        )),
        "{calls}"
    );
}

#[test]
fn a_plan_base_that_is_not_in_the_serving_clone_is_refused_before_anyone_signs() {
    let w = world();
    let t = std::fs::read_to_string(&w.targets).unwrap();
    let plan = t
        .lines()
        .find(|l| l.starts_with("plan"))
        .unwrap()
        .split('\'')
        .nth(1)
        .unwrap()
        .to_string();
    let text = std::fs::read_to_string(&plan).unwrap();
    std::fs::write(&plan, text.replace("base='main'", "base='gh/main'")).unwrap();
    let o = orders(&w, &[]);
    assert!(!o.status.success());
    let out = String::from_utf8(o.stdout).unwrap();
    assert!(
        out.starts_with("# o/r: the plan's base `gh/main` does not resolve in the serving clone"),
        "{out}"
    );
    assert!(!out.contains("cake serve o/r"), "no line to queue: {out}");
    // and a signed order for it sends nothing, saying why
    inbox(
        &w,
        &[serde_json::json!({"msg_id": "m1", "from": "bobby", "text": format!("cake serve o/r pr/1 plan {}", "1".repeat(64))})],
    );
    serve(&w);
    let calls = std::fs::read_to_string(&w.log).unwrap();
    assert!(!calls.contains("-X POST"), "{calls}");
    assert!(calls.contains("base `gh/main` does not resolve"), "{calls}");
}

#[test]
fn a_refusal_names_the_hash_signed_serve_computed_and_the_one_signed() {
    let w = world();
    let real = plan_sha(&w);
    let stale = "0".repeat(64);
    inbox(
        &w,
        &[serde_json::json!({"msg_id": "m1", "from": "bobby", "text": format!("cake serve o/r pr/1 plan {stale}")})],
    );
    serve(&w);
    let calls = std::fs::read_to_string(&w.log).unwrap();
    assert!(
        calls.contains(&format!("signed {stale}, signed-serve computed {real}")),
        "{calls}"
    );
    assert!(!calls.contains("-X POST"), "{calls}");
}

#[test]
fn an_order_is_exactly_the_one_form() {
    // tested through the binary's refusals above; the grammar itself:
    let ok = format!("cake serve o/r pr/1 plan {}", "a".repeat(64));
    let w = world();
    inbox(
        &w,
        &[serde_json::json!({"msg_id": "m", "from": "bobby", "text": ok.to_uppercase()})],
    );
    serve(&w);
    assert!(
        std::fs::read_to_string(&w.log)
            .unwrap()
            .contains("not an order")
    );
}

#[test]
fn a_listed_fleet_sender_may_order_and_gets_the_reply() {
    let w = world();
    let sha = plan_sha(&w);
    // `senders` is top-level TOML, so it goes before the [[target]] table
    let t = std::fs::read_to_string(&w.targets).unwrap();
    std::fs::write(&w.targets, format!("senders = ['bobby', 'claude-break-glass']\n{t}")).unwrap();
    inbox(
        &w,
        &[
            serde_json::json!({"msg_id": "m1", "from": "someone", "text": format!("cake serve o/r pr/1 plan {sha}")}),
            serde_json::json!({"msg_id": "m2", "from": "claude-break-glass", "text": format!("cake serve o/r pr/1 plan {sha}")}),
        ],
    );
    serve(&w);
    let calls = std::fs::read_to_string(&w.log).unwrap();
    assert_eq!(calls.matches("gh api -X POST repos/o/r/pulls").count(), 1, "{calls}");
    assert!(
        calls.contains("chitin say --as cake-serve claude-break-glass pr/1: served https://github.com/o/r/pull/7"),
        "{calls}"
    );
    assert!(!calls.contains("say --as cake-serve someone"), "{calls}");
}

mod common;
