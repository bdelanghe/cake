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
    // the approver's signing key is a throwaway one, trusted by this clone alone (never the
    // host's): signed-serve signs what it pushes with it; the world's own commits stay unsigned
    let key = root.join("signing-key");
    let made = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-C", "t", "-f"])
        .arg(&key)
        .status()
        .unwrap();
    assert!(made.success());
    let pubkey = std::fs::read_to_string(key.with_extension("pub")).unwrap();
    std::fs::write(root.join("allowed-signers"), format!("t@t {pubkey}")).unwrap();
    for (k, v) in [
        ("commit.gpgsign", "false".to_string()),
        ("gpg.format", "ssh".to_string()),
        ("user.signingkey", key.display().to_string()),
        (
            "gpg.ssh.allowedSignersFile",
            root.join("allowed-signers").display().to_string(),
        ),
    ] {
        git(&work, &["config", k, &v]);
    }
    std::fs::write(work.join("a.txt"), "a\n").unwrap();
    git(&work, &["add", "-A"]);
    git(&work, &["commit", "-qm", "base"]);
    git(&work, &["checkout", "-qb", "wip"]);
    std::fs::write(work.join("a.txt"), "a\nA\n").unwrap();
    std::fs::write(work.join("b.txt"), "b\n").unwrap();
    // an intent record on each slice's file, so their PR fields render (the plan keeps .qual out)
    let intent = |id: &str, file: &str, why: &str| {
        format!(
            r#"{{"metabox":"1","type":"annotation","subject":"{file}","issuer":"seat:t","created_at":"2026-12-02T00:00:00Z","id":"{id}","body":{{"kind":"intent","summary":"{why}"}}}}"#
        )
    };
    std::fs::write(
        work.join(".qual"),
        format!("{}\n{}\n", intent("i1", "a.txt", "A grows"), intent("i2", "b.txt", "B arrives")),
    )
    .unwrap();
    // the plan is committed in the wip, the only place it is read from
    std::fs::create_dir_all(work.join("cake/live")).unwrap();
    std::fs::write(
        work.join(PLAN),
        "[meta]\nbase='main'\n[[slice]]\nid='pr/1'\ntake=['a.txt']\n[[slice]]\nid='pr/2'\ntake=['b.txt']\n[fridge]\ntake=[]\nnever=['.qual','cake/live/**']\n",
    )
    .unwrap();
    git(&work, &["add", "-A"]);
    git(&work, &["commit", "-qm", "wip: all"]);
    let wip = git(&work, &["rev-parse", "wip"]);
    git(&root, &["init", "-q", "--bare", origin.to_str().unwrap()]);
    git(
        &work,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    git(&work, &["push", "-q", "origin", "main"]);
    let targets = root.join("targets.toml");
    std::fs::write(
        &targets,
        format!(
            "[[target]]\nrepo = 'o/r'\nclone = '{}'\nplan = '{PLAN}'\nwip = '{wip}'\n",
            work.display()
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
             *\\ repos/o/r\\ -i) printf 'HTTP/2.0 200 OK\\n\\n{{\"default_branch\":\"main\",\"full_name\":\"o/r\"}}' ;;\n\
             */check-runs*) printf 'HTTP/2.0 200 OK\\n\\n{{\"total_count\":0,\"check_runs\":[]}}' ;;\n\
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

/// Where the plan is, in the wip.
const PLAN: &str = "cake/live/pr.toml";

/// A plan a test edited, committed into the wip the targets pin. `unpinned` (a file) leaves the edit on disk only.
fn pin_the_plan(w: &World) {
    let edited = !git(&w.work, &["status", "--porcelain", "--", PLAN]).is_empty();
    if !edited || w.state.parent().unwrap().join("unpinned").exists() {
        return;
    }
    let old = git(&w.work, &["rev-parse", "wip"]);
    git(&w.work, &["commit", "-q", "--amend", "--no-edit", "--", PLAN]);
    let new = git(&w.work, &["rev-parse", "wip"]);
    let t = std::fs::read_to_string(&w.targets).unwrap();
    std::fs::write(&w.targets, t.replace(&old, &new)).unwrap();
}

fn cake(w: &World, args: &[&str]) -> std::process::Output {
    pin_the_plan(w);
    Command::new(env!("CARGO_BIN_EXE_cake"))
        .current_dir(&w.work)
        // never the host's state folder: a served slice asks for fresh shop snapshots there
        .env("XDG_STATE_HOME", concat!(env!("CARGO_TARGET_TMPDIR"), "/xdg-state"))
        .env("CAKE_GH", &w.gh)
        .env("CAKE_CHITIN", &w.chitin)
        .args(args)
        .output()
        .unwrap()
}

/// The request hash a signed dry run prints for one slice or the whole plan.
fn dry_run_sha(w: &World, only: Option<&str>) -> String {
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
    let (plan, wip) = (field("plan"), field("wip"));
    let mut a: Vec<&str> = vec![
        "serve",
        "pr",
        "--github-repo",
        "o/r",
        "--update",
        "--github",
        "gh",
        "--keep-stack-lines",
        "--plan",
        plan.as_str(),
        "--wip",
        wip.as_str(),
    ];
    if let Some(slice) = only {
        a.extend(["--only", slice]);
    }
    a.extend(["--dry-run", "--json"]);
    let o = cake(w, &a);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    v["plan_sha256"].as_str().unwrap().to_string()
}

/// The sha256 a one-slice order for pr/1 names: the last word of what `signed-orders` prints for it.
fn plan_sha(w: &World) -> String {
    let o = orders(w, &["--slice", "pr/1"]);
    let out = String::from_utf8(o.stdout).unwrap();
    out.trim().rsplit(' ').next().unwrap().to_string()
}

fn whole_plan_sha(w: &World) -> String {
    dry_run_sha(w, None)
}

/// Make the stand-in gh number the pull requests it creates 7, 8, ... (it answers 7 to every
/// create otherwise), so a reply's links can be told apart. Shell builtins only.
fn number_the_pulls(w: &World) {
    let count = w.state.parent().unwrap().join("pulls.count");
    let c = count.display().to_string();
    let old = "*) printf 'HTTP/2.0 201 Created\\n\\n{\"number\":7}' ;;";
    let new = [
        "*-X\\ POST\\ repos/o/r/pulls\\ *) n=6; [ -f '",
        c.as_str(),
        "' ] && read n < '",
        c.as_str(),
        "'; n=$((n+1)); echo $n > '",
        c.as_str(),
        "'; printf 'HTTP/2.0 201 Created\\n\\n{\"number\":%s}' \"$n\" ;;\n*) n=7; [ -f '",
        c.as_str(),
        "' ] && read n < '",
        c.as_str(),
        "'; printf 'HTTP/2.0 201 Created\\n\\n{\"number\":%s}' \"$n\" ;;",
    ]
    .concat();
    let body = std::fs::read_to_string(&w.gh).unwrap();
    assert!(body.contains(old), "{body}");
    script(&w.gh, &body.replace(old, &new));
}

/// One quoted field of the targets file (`plan`, as the file the work tree has of it, or `wip`).
fn target_field(w: &World, key: &str) -> String {
    let t = std::fs::read_to_string(&w.targets).unwrap();
    let v = t
        .lines()
        .find(|l| l.starts_with(key))
        .unwrap()
        .split('\'')
        .nth(1)
        .unwrap();
    if key == "plan" {
        return w.work.join(v).display().to_string();
    }
    v.to_string()
}

/// What `signed-orders --plan-order` prints.
fn plan_order_listing(w: &World) -> String {
    let o = orders(w, &["--plan-order"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8(o.stdout).unwrap()
}

/// The sha256 the plan order names: the last word of the one line that is not a comment.
fn plan_order_sha(w: &World) -> String {
    let out = plan_order_listing(w);
    let line = out.lines().last().unwrap();
    assert!(line.starts_with("cake serve o/r all 2 slices plan "), "{out}");
    line.rsplit(' ').next().unwrap().to_string()
}

/// The commit `cake bake` makes for each slice's branch, in plan order (a dry bake).
fn baked_commits(w: &World) -> Vec<String> {
    let (plan, wip) = (target_field(w, "plan"), target_field(w, "wip"));
    let o = cake(
        w,
        &["bake", "--plan", plan.as_str(), "--wip", wip.as_str(), "--json"],
    );
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    v["branches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["commit"].as_str().unwrap().to_string())
        .collect()
}

/// Make the stand-in gh run this shell command the moment a pull request is created.
fn when_a_pull_is_created(w: &World, command: &str) {
    let old = "*) printf 'HTTP/2.0 201 Created\\n\\n{\"number\":7}' ;;";
    let new = format!(
        "*-X\\ POST\\ repos/o/r/pulls*) {command}; printf 'HTTP/2.0 201 Created\\n\\n{{\"number\":7}}' ;;\n{old}"
    );
    let body = std::fs::read_to_string(&w.gh).unwrap();
    assert!(body.contains(old), "{body}");
    script(&w.gh, &body.replace(old, &new));
}

/// What origin holds for `branch`, checked to be the approver's signed copy of `baked`: the same
/// tree, author and message, and a signature git verifies as good (`%G?` is `G`).
fn signed_copy_on_origin(w: &World, branch: &str, baked: &str) -> String {
    let held = git(&w.origin, &["rev-parse", &format!("refs/heads/{branch}")]);
    let f = |c: &str| git(&w.work, &["log", "-1", "--format=%T %an %ae %ad %B", c]);
    assert_eq!(f(&held), f(baked), "{branch}: {held} is not a copy of {baked}");
    assert_eq!(git(&w.work, &["log", "-1", "--format=%G?", &held]), "G", "{branch}: {held}");
    held
}

fn cake_branches_on_origin(w: &World) -> String {
    git(
        &w.origin,
        &["for-each-ref", "--format=%(refname)", "refs/heads/cake"],
    )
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

/// A served branch carries only commits signed by the approver: signed-serve signs what it pushes,
/// and a commit git does not verify as signed (here the key is no longer trusted) is never pushed,
/// with no unsigned fallback; the reply says why and no pull request is touched.
#[test]
fn a_slice_whose_commits_do_not_verify_as_signed_is_never_pushed() {
    let w = world();
    let commits = baked_commits(&w);
    let sha = plan_sha(&w);
    let allowed = w.state.parent().unwrap().join("allowed-signers");
    let trusted = std::fs::read_to_string(&allowed).unwrap();
    std::fs::write(&allowed, "").unwrap();
    inbox(
        &w,
        &[serde_json::json!({"msg_id": "m1", "from": "bobby", "text": format!("cake serve o/r pr/1 plan {sha}")})],
    );
    serve(&w);
    let calls = std::fs::read_to_string(&w.log).unwrap();
    assert!(
        calls.contains("chitin say --as cake-serve bobby pr/1: nothing was sent: ")
            && calls.contains("not every commit is signed by the approver"),
        "{calls}"
    );
    assert!(cake_branches_on_origin(&w).is_empty(), "{calls}");
    assert!(!calls.contains("-X POST"), "{calls}");
    // trusted again, the same order is carried out, and origin holds the signed copy
    std::fs::write(&allowed, trusted).unwrap();
    inbox(
        &w,
        &[serde_json::json!({"msg_id": "m2", "from": "bobby", "text": format!("cake serve o/r pr/1 plan {sha}")})],
    );
    serve(&w);
    let calls = std::fs::read_to_string(&w.log).unwrap();
    assert!(calls.contains("bobby pr/1: served https://github.com/o/r/pull/7"), "{calls}");
    signed_copy_on_origin(&w, "cake/pr/1", &commits[0]);
}

#[test]
fn a_refused_order_is_answered_on_its_own_thread() {
    // the clax order of 2026-12-12: refused, and the refusal went unthreaded to bobby's inbox, so it looked silent
    let w = world();
    let wrong = "1".repeat(64);
    inbox(
        &w,
        &[serde_json::json!({"msg_id": "m1", "conversation_id": "clax-plan-1", "from": "bobby",
            "text": format!("cake serve o/r pr/1 plan {wrong}")})],
    );
    serve(&w);
    let calls = std::fs::read_to_string(&w.log).unwrap();
    assert!(
        calls.contains(
            "chitin say --as cake-serve --conversation clax-plan-1 --in-reply-to m1 bobby "
        ),
        "{calls}"
    );
    assert!(!calls.contains("chitin say --as cake-serve bobby"), "{calls}");
    assert!(cake_branches_on_origin(&w).is_empty(), "{calls}");
}

#[test]
fn a_targets_intents_map_is_rendered_hashed_and_sent_and_a_changed_map_is_refused() {
    let w = world();
    let without = orders(&w, &["--slice", "pr/1"]);
    let map = w.targets.parent().unwrap().join("intents.json");
    let write = |title: &str| {
        let text = serde_json::json!({"generated": "2026-12-02T00:00:00Z", "slices": [
            {"repo": "o/r", "slice": "pr/1", "node": "item:n",
             "intent": {"title": title, "nodeTitle": title, "step": title}}]});
        std::fs::write(&map, text.to_string()).unwrap();
    };
    write("From the cycle");
    let t = std::fs::read_to_string(&w.targets).unwrap();
    std::fs::write(&w.targets, format!("{t}intents = '{}'\n", map.display())).unwrap();
    let with = orders(&w, &["--slice", "pr/1"]);
    assert!(with.status.success(), "{}", String::from_utf8_lossy(&with.stderr));
    assert_ne!(without.stdout, with.stdout, "the map is part of what is signed");
    let with = String::from_utf8(with.stdout).unwrap();
    let line = with.lines().last().unwrap().to_string();
    let order = |id: &str| {
        inbox(
            &w,
            &[serde_json::json!({"msg_id": id, "from": "bobby", "text": line})],
        );
        serve(&w);
        std::fs::read_to_string(&w.log).unwrap()
    };
    // a map changed after the signature sends nothing
    write("Changed since");
    let calls = order("m1");
    assert!(calls.contains("the plan changed since it was approved"), "{calls}");
    assert!(!calls.contains("gh api -X POST repos/o/r/pulls"), "{calls}");
    // the signed map is served: what was hashed is what is sent
    write("From the cycle");
    let calls = order("m2");
    assert!(
        calls.contains("pr/1: served https://github.com/o/r/pull/7"),
        "{calls}"
    );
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
    // above each line, what signing it does: the push, then everything it sends
    let commits = baked_commits(&w);
    for (n, c, base) in [(1, &commits[0], "main"), (2, &commits[1], "cake/pr/1")] {
        assert!(
            out.contains(&format!(
                "# o/r pr/{n}: branch cake/pr/{n}, origin has none, pushed as {c}: created\n# o/r pr/{n}: opens a new pull request ready for review, base \"{base}\", title "
            )),
            "{out}"
        );
    }
    let lines: Vec<&str> = out.lines().filter(|l| !l.starts_with('#')).collect();
    assert_eq!(lines.len(), 2, "{out}");
    let sha1 = plan_sha(&w);
    assert_ne!(sha1, dry_run_sha(&w, Some("pr/1")), "it covers the commit too");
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
    let one = String::from_utf8(one.stdout).unwrap();
    assert_eq!(one.lines().last(), Some(lines[0]), "{one}");
    assert!(!one.contains("pr/2"), "{one}");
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

/// Replace the plan's slice pr/1 with one that has these extra fields.
fn pr_1_also(w: &World, fields: &str) {
    let plan = target_field(w, "plan");
    let text = std::fs::read_to_string(&plan).unwrap();
    assert!(text.contains("id='pr/1'\n"), "{text}");
    std::fs::write(&plan, text.replace("id='pr/1'\n", &format!("id='pr/1'\n{fields}"))).unwrap();
}

#[test]
fn an_order_names_nobody_while_the_checks_are_not_known_to_pass_and_a_plan_draft_flag_is_refused() {
    let people = "reviewers=['ann','bo']\nassignees=['cy']\nlabels=['l1']\n";
    // a new pull request has no passing checks yet: nobody is named above the order, in either
    // form, and the label is still shown
    let w = world();
    pr_1_also(&w, people);
    for extra in [vec!["--slice", "pr/1"], vec!["--plan-order"]] {
        let out = String::from_utf8(orders(&w, &extra).stdout).unwrap();
        // labels are derived, so the plan's typed one is neither sent nor shown
        let line = "# o/r pr/1: the new pull request: labels become exactly: cake\n";
        assert!(out.contains(line), "{line}: {out}");
        assert!(!out.contains("l1\n"), "{out}");
        assert!(!out.contains("asks for review") && !out.contains("assigns:"), "{out}");
    }
    // an old plan's `draft = true` is a static PR value: the order is refused, naming the slice
    // and the key, and nothing is served
    let w = world();
    pr_1_also(&w, &format!("draft=true\n{people}"));
    let o = orders(&w, &["--slice", "pr/1"]);
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(said.contains("static PR values (pr/1: draft)"), "{said}");
    assert!(!said.contains("opens a new pull request"), "{said}");
}

#[test]
fn a_slice_plated_in_the_wip_is_ordered_ready_as_before_and_a_pins_file_in_the_clone_changes_nothing() {
    let w = world();
    pin_the_plan(&w);
    let unplated = String::from_utf8(orders(&w, &["--slice", "pr/1"]).stdout).unwrap();
    assert!(unplated.contains("opens a new pull request ready for review"), "{unplated}");
    // a pins file in the serving clone's own folder is not the wip's: the order stays as it was
    let unplated_sha = plan_sha(&w);
    std::fs::write(
        w.work.join("cake.pins"),
        "[[pin]]\nslice='pr/1'\ntree='0'\nbody_sha256='0'\n",
    )
    .unwrap();
    assert_eq!(plan_sha(&w), unplated_sha);
    std::fs::remove_file(w.work.join("cake.pins")).unwrap();
    // plated beside the plan and committed in the wip: the wip commit changes, so the order does
    let o = cake(
        &w,
        &["plate", "pr/1", "--plan", PLAN, "--wip", "wip", "--pins", "cake/live/cake.pins"],
    );
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let old = git(&w.work, &["rev-parse", "wip"]);
    git(&w.work, &["add", "cake/live/cake.pins"]);
    git(&w.work, &["commit", "-q", "--amend", "--no-edit"]);
    let new = git(&w.work, &["rev-parse", "wip"]);
    let t = std::fs::read_to_string(&w.targets).unwrap();
    std::fs::write(&w.targets, t.replace(&old, &new)).unwrap();
    // every pull request opens ready and its people wait for passing checks, so plating changes
    // nothing that is sent: the order is the one the unplated slice had
    let ready = String::from_utf8(orders(&w, &["--slice", "pr/1"]).stdout).unwrap();
    assert!(ready.contains("opens a new pull request ready for review"), "{ready}");
    assert_eq!(plan_sha(&w), unplated_sha);
    // and serve, re-deriving it with the same pins, sends it ready
    let line = ready.lines().last().unwrap();
    inbox(
        &w,
        &[serde_json::json!({"msg_id": "m1", "from": "bobby", "text": line})],
    );
    serve(&w);
    let calls = std::fs::read_to_string(&w.log).unwrap();
    assert!(calls.contains("pr/1: served "), "{calls}");
    assert!(!calls.contains("\"draft\":true"), "{calls}");
}

#[test]
fn an_order_signed_before_a_person_was_added_asks_no_one_and_one_signed_before_the_code_changed_sends_nothing() {
    // a person added after the signature waits for passing checks like any other: the new pull
    // request has none, so the signed order is served as it was shown and nobody is asked
    let w = world();
    let old = plan_sha(&w);
    pr_1_also(&w, "reviewers=['ann']\n");
    inbox(
        &w,
        &[serde_json::json!({"msg_id": "m0", "from": "bobby", "text": format!("cake serve o/r pr/1 plan {old}")})],
    );
    serve(&w);
    let calls = std::fs::read_to_string(&w.log).unwrap();
    assert!(calls.contains("pr/1: served "), "{calls}");
    assert!(!calls.contains("requested_reviewers"), "{calls}");
    let refused = |w: &World, id: &str| {
        inbox(
            w,
            &[serde_json::json!({"msg_id": id, "from": "bobby", "text": format!("cake serve o/r pr/1 plan {old}")})],
        );
        serve(w);
        let calls = std::fs::read_to_string(&w.log).unwrap();
        assert!(calls.contains("the plan changed since it was approved"), "{calls}");
        assert!(!calls.contains("-X POST"), "{calls}");
        assert!(cake_branches_on_origin(w).is_empty(), "{calls}");
    };
    // the requests are the same and the commit is not: the push was not the one shown
    let w = world();
    let requests = dry_run_sha(&w, Some("pr/1"));
    let wip = git(&w.work, &["rev-parse", "wip"]);
    std::fs::write(w.work.join("a.txt"), "a\nB\n").unwrap();
    git(&w.work, &["add", "-A"]);
    git(&w.work, &["commit", "-q", "--amend", "--no-edit"]);
    let wip2 = git(&w.work, &["rev-parse", "wip"]);
    let t = std::fs::read_to_string(&w.targets).unwrap();
    std::fs::write(&w.targets, t.replace(&wip, &wip2)).unwrap();
    assert_eq!(dry_run_sha(&w, Some("pr/1")), requests);
    refused(&w, "m2");
}

/// A wip is one commit on the plan's base (bobby, 2026-12-15): a pinned wip of two commits gets
/// no order line, and a signed order for it sends nothing, naming the wip, the base and the fix.
#[test]
fn a_wip_of_two_commits_is_not_served() {
    let w = world();
    let wip = git(&w.work, &["rev-parse", "wip"]);
    let main = git(&w.work, &["rev-parse", "main"]);
    let two = git(&w.work, &["commit-tree", &format!("{wip}^{{tree}}"), "-p", &wip, "-m", "wip: a second commit"]);
    let t = std::fs::read_to_string(&w.targets).unwrap();
    assert!(t.contains(&wip), "{t}");
    std::fs::write(&w.targets, t.replace(&wip, &two)).unwrap();
    let o = orders(&w, &[]);
    assert!(!o.status.success());
    let out = String::from_utf8(o.stdout).unwrap();
    assert!(out.contains(&format!("the wip {two} is not one commit on the base {main}")), "{out}");
    assert!(out.contains("cake stand --flatten"), "{out}");
    assert!(!out.contains("cake serve o/r"), "no line to queue: {out}");
    inbox(
        &w,
        &[serde_json::json!({"msg_id": "m1", "from": "bobby", "text": format!("cake serve o/r pr/1 plan {}", "1".repeat(64))})],
    );
    serve(&w);
    let calls = std::fs::read_to_string(&w.log).unwrap();
    assert!(!calls.contains("-X POST"), "{calls}");
    assert!(calls.contains("is not one commit on the base"), "{calls}");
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
    let plan = w.work.join(plan);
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

#[test]
fn one_plan_order_serves_every_slice_in_plan_order_and_replies_with_every_link() {
    let w = world();
    number_the_pulls(&w);
    let sha = plan_order_sha(&w);
    // the plan order's hash is its own: neither a slice's request hash nor the whole plan's
    assert_ne!(sha, plan_sha(&w));
    assert_ne!(sha, whole_plan_sha(&w));
    inbox(
        &w,
        &[serde_json::json!({"msg_id": "m1", "from": "bobby", "text": format!("cake serve o/r all 2 slices plan {sha}")})],
    );
    serve(&w);
    let calls = std::fs::read_to_string(&w.log).unwrap();
    // pushed: both baked branches, and only them
    assert_eq!(
        cake_branches_on_origin(&w),
        "refs/heads/cake/pr/1\nrefs/heads/cake/pr/2",
        "{calls}"
    );
    // served: one create per slice, pr/1 before pr/2
    assert_eq!(
        calls.matches("gh api -X POST repos/o/r/pulls").count(),
        2,
        "{calls}"
    );
    // one reply: the plan, then every slice with its link
    assert!(
        calls.contains(&format!(
            "chitin say --as cake-serve bobby o/r: all 2 slices served (plan sha256 {sha})\npr/1: served https://github.com/o/r/pull/7\npr/2: served https://github.com/o/r/pull/8"
        )),
        "{calls}"
    );
    assert_eq!(calls.matches("chitin say").count(), 1, "{calls}");
    assert!(calls.contains("chitin ack m1 done"), "{calls}");
    // a second run answers nothing again and creates nothing
    let before = calls.len();
    serve(&w);
    let after = std::fs::read_to_string(&w.log).unwrap();
    assert!(!after[before..].contains("chitin say"), "{after}");
    assert!(!after[before..].contains("-X POST"), "{after}");
}

/// Make the stand-in gh answer that each slice's branch has an open pull request (7 and 8) and that
/// the first is in stack 384 with one the plan does not serve. Recorded replies, fields in place.
fn stacked_on_github(w: &World) {
    stacked_on_github_with(w, [8, 7]);
}

/// The same, with the stack's two members named: in the plan's order they would not come apart, so
/// they are in the reverse order; `[7, 99]` is a stack holding a pull request the plan does not serve.
fn stacked_on_github_with(w: &World, members: [u64; 2]) {
    let root = w.state.parent().unwrap();
    let mut arms = String::new();
    let mut answer = |pattern: &str, name: &str, v: serde_json::Value| {
        let f = root.join(name);
        std::fs::write(&f, v.to_string()).unwrap();
        arms.push_str(&format!(
            "{pattern}) printf 'HTTP/2.0 200 OK\\n\\n'; cat '{}' ;;\n",
            f.display()
        ));
    };
    for (n, slice) in [(7, "1"), (8, "2")] {
        let mut v: serde_json::Value = serde_json::from_str(include_str!(
            "../../cake-gh/tests/golden/github/cake/pulls-create-2.json"
        ))
        .unwrap();
        v["number"] = serde_json::json!(n);
        v["head"]["ref"] = serde_json::json!(format!("cake/pr/{slice}"));
        answer(
            &format!("*-X\\ GET\\ repos/o/r/pulls*cake%2Fpr%2F{slice}*"),
            &format!("pull-{n}.json"),
            serde_json::json!([v]),
        );
    }
    let mut s: serde_json::Value = serde_json::from_str(include_str!(
        "../../cake-gh/tests/golden/github/cake/stacks-create-4.json"
    ))
    .unwrap();
    s["number"] = serde_json::json!(384);
    s["pull_requests"][0]["number"] = serde_json::json!(members[0]);
    s["pull_requests"][1]["number"] = serde_json::json!(members[1]);
    answer(
        "*-X\\ GET\\ repos/o/r/stacks*",
        "stacks.json",
        serde_json::json!([s]),
    );
    let old = "*-X\\ GET*)";
    let body = std::fs::read_to_string(&w.gh).unwrap();
    assert!(body.contains(old), "{body}");
    script(&w.gh, &body.replacen(old, &format!("{arms}{old}"), 1));
}

#[test]
fn a_plan_order_takes_a_stack_apart_before_the_first_slice_and_makes_it_after_the_last() {
    let w = world();
    stacked_on_github(&w);
    // the signer reads it before signing
    let listing = plan_order_listing(&w);
    assert!(
        listing.contains("it takes stack #384 (holding #8 #7) apart before the first slice, makes a stack of 2 pull requests after the last slice; it cannot close"),
        "{listing}"
    );
    let sha = plan_order_sha(&w);
    inbox(
        &w,
        &[serde_json::json!({"msg_id": "m1", "from": "bobby", "text": format!("cake serve o/r all 2 slices plan {sha}")})],
    );
    serve(&w);
    let calls = std::fs::read_to_string(&w.log).unwrap();
    let at = |what: &str| calls.find(what).unwrap_or_else(|| panic!("{what}: {calls}"));
    let apart = at("-X POST repos/o/r/stacks/384/unstack");
    let first = at("-X PATCH repos/o/r/pulls/7");
    let last = at("-X PATCH repos/o/r/pulls/8");
    let made = at("-X POST repos/o/r/stacks -i");
    assert!(apart < first && first < last && last < made, "{calls}");
    assert!(calls.contains("\nstack: made"), "{calls}");
    // a one-slice order leaves stacks alone
    let w = world();
    stacked_on_github(&w);
    let sha = plan_sha(&w);
    inbox(
        &w,
        &[serde_json::json!({"msg_id": "m1", "from": "bobby", "text": format!("cake serve o/r pr/1 plan {sha}")})],
    );
    serve(&w);
    let calls = std::fs::read_to_string(&w.log).unwrap();
    assert!(calls.contains("-X PATCH repos/o/r/pulls/7"), "{calls}");
    assert!(!calls.contains("-X POST repos/o/r/stacks"), "{calls}");
}

/// Stack 384 holds #99, which no slice serves: taking it apart would pull #99 out unseen, so there
/// is no plan order at all, and the refusal names the stack and the member.
#[test]
fn a_plan_order_that_would_pull_a_foreign_pull_request_out_of_its_stack_is_refused() {
    let w = world();
    stacked_on_github_with(&w, [7, 99]);
    // a plan with no order exits non-zero (as for an unresolved base); the refusal is on stdout
    let o = orders(&w, &["--plan-order"]);
    assert!(!o.status.success());
    let listing = String::from_utf8(o.stdout).unwrap();
    assert!(
        listing.contains("stack #384 (#7, #99) would be taken apart, and #99 not in this plan would leave it"),
        "{listing}"
    );
    assert!(!listing.contains("cake serve o/r all 2 slices plan"), "{listing}");
}

#[test]
fn a_stack_that_does_not_come_apart_stops_the_order_before_any_branch_is_pushed() {
    let w = world();
    stacked_on_github(&w);
    let sha = plan_order_sha(&w);
    let old = "*-X\\ GET*)";
    let body = std::fs::read_to_string(&w.gh).unwrap();
    let refuse = "*unstack*) printf 'HTTP/2.0 422 Unprocessable Entity\\n\\n{}' ;;\n";
    script(&w.gh, &body.replacen(old, &format!("{refuse}{old}"), 1));
    inbox(
        &w,
        &[serde_json::json!({"msg_id": "m1", "from": "bobby", "text": format!("cake serve o/r all 2 slices plan {sha}")})],
    );
    serve(&w);
    let calls = std::fs::read_to_string(&w.log).unwrap();
    assert!(calls.contains("a stack did not come apart (0 of 1 did before it)"), "{calls}");
    assert!(!calls.contains("-X PATCH"), "{calls}");
    assert_eq!(cake_branches_on_origin(&w), "", "{calls}");
}

#[test]
fn a_plan_order_with_the_wrong_count_sends_nothing_and_names_both_counts() {
    let w = world();
    let sha = plan_order_sha(&w);
    inbox(
        &w,
        &[serde_json::json!({"msg_id": "m1", "from": "bobby", "text": format!("cake serve o/r all 3 slices plan {sha}")})],
    );
    serve(&w);
    let calls = std::fs::read_to_string(&w.log).unwrap();
    assert!(!calls.contains("-X POST"), "{calls}");
    assert!(cake_branches_on_origin(&w).is_empty(), "{calls}");
    assert!(
        calls.contains(
            "chitin say --as cake-serve bobby o/r: nothing was sent: the order names 3 slices and the plan has 2: signed 3, signed-serve counted 2 for o/r"
        ),
        "{calls}"
    );
}

#[test]
fn a_plan_order_with_the_wrong_hash_sends_nothing_and_names_both_hashes() {
    let w = world();
    let real = plan_order_sha(&w);
    // a slice's own request hash is not the plan order's, and neither is the whole-plan request
    // hash (the dry run's): signing either orders no plan
    for (id, wrong) in [
        ("m1", "0".repeat(64)),
        ("m2", plan_sha(&w)),
        ("m3", whole_plan_sha(&w)),
    ] {
        inbox(
            &w,
            &[serde_json::json!({"msg_id": id, "from": "bobby", "text": format!("cake serve o/r all 2 slices plan {wrong}")})],
        );
        serve(&w);
        let calls = std::fs::read_to_string(&w.log).unwrap();
        assert!(!calls.contains("-X POST"), "{calls}");
        assert!(cake_branches_on_origin(&w).is_empty(), "{calls}");
        assert!(
            calls.contains(&format!(
                "signed {wrong}, signed-serve computed {real} for o/r all 2 slices; nothing was sent"
            )),
            "{calls}"
        );
    }
}

#[test]
fn a_malformed_plan_order_is_not_an_order_and_a_slice_named_all_is_a_slice_order() {
    let w = world();
    let sha = plan_order_sha(&w);
    let malformed = [
        format!("cake serve o/r all 02 slices plan {sha}"),
        format!("cake serve o/r all 0 slices plan {sha}"),
        format!("cake serve o/r all 2 slices plan {}", sha.to_uppercase()),
        format!("cake serve o/r all 2 slices plan {sha} now"),
        format!("cake serve o/r all 2 slices of the plan {sha}"),
        format!("# cake serve o/r all 2 slices plan {sha}"),
    ];
    let mut msgs: Vec<serde_json::Value> = malformed
        .iter()
        .enumerate()
        .map(|(i, text)| serde_json::json!({"msg_id": format!("m{i}"), "from": "bobby", "text": text}))
        .collect();
    // six words: `all` is the slice's name here, and the plan has no such slice
    msgs.push(
        serde_json::json!({"msg_id": "all", "from": "bobby", "text": format!("cake serve o/r all plan {sha}")}),
    );
    inbox(&w, &msgs);
    serve(&w);
    let calls = std::fs::read_to_string(&w.log).unwrap();
    assert_eq!(
        calls
            .matches("chitin say --as cake-serve bobby not an order")
            .count(),
        malformed.len(),
        "{calls}"
    );
    assert!(
        calls.contains("chitin say --as cake-serve bobby all: nothing was sent"),
        "{calls}"
    );
    assert!(!calls.contains("-X POST"), "{calls}");
    assert!(cake_branches_on_origin(&w).is_empty(), "{calls}");
}

#[test]
fn a_queued_order_carries_its_printed_lines_as_the_effect_bobby_reads() {
    let w = world();
    let listing = String::from_utf8(orders(&w, &[]).stdout).unwrap();
    let o = orders(&w, &["--queue"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(String::from_utf8(o.stdout).unwrap(), listing);
    let calls = std::fs::read_to_string(&w.log).unwrap();
    let said: Vec<&str> = calls.lines().filter(|l| l.starts_with("chitin say")).collect();
    assert_eq!(said.len(), 2, "one per slice: {calls}");
    for (slice, call) in ["pr/1", "pr/2"].iter().zip(&said) {
        let of = format!("# o/r {slice}: ");
        let does: Vec<&str> = listing.lines().filter(|l| l.starts_with(&of)).map(|l| &l[2..]).collect();
        assert!(does.len() > 1 && does[0].contains("created"), "{listing}");
        let start = format!("cake serve o/r {slice} plan ");
        let order = listing.lines().find(|l| l.starts_with(&start)).unwrap();
        let head = format!("chitin say --as bobby --queue --ask cake serve o/r {slice} --why ");
        assert!(call.starts_with(&head), "{call}");
        assert!(call.contains(&format!(" --effect {} --undo partly --undo-how ", does.join("; "))), "{call}");
        assert!(call.ends_with(&format!(" cake-serve {order}")), "{call}");
    }
}

#[test]
fn an_order_whose_lines_chitin_would_cut_queues_nothing() {
    let w = world();
    // a whole plan's lines are longer than chitin keeps
    let o = orders(&w, &["--plan-order", "--queue"]);
    assert!(!o.status.success());
    let err = String::from_utf8_lossy(&o.stderr);
    // refused for its length, not as a line that is not an order (whose refusal also says
    // "nothing was queued")
    assert!(err.contains("its effect is") && err.contains("nothing was queued"), "{err}");
    // and one slice that does not fit leaves the one that does unqueued
    // (a long title, from pr/2's intent: the people a plan names wait for passing checks, so they
    // are not in a new pull request's order)
    let file = w.work.join(".qual");
    let text = std::fs::read_to_string(&file).unwrap();
    let long = format!("B arrives{}", "t".repeat(300));
    std::fs::write(&file, text.replace("B arrives", &long)).unwrap();
    let old = git(&w.work, &["rev-parse", "wip"]);
    git(&w.work, &["add", ".qual"]);
    git(&w.work, &["commit", "-q", "--amend", "--no-edit"]);
    let new = git(&w.work, &["rev-parse", "wip"]);
    let t = std::fs::read_to_string(&w.targets).unwrap();
    std::fs::write(&w.targets, t.replace(&old, &new)).unwrap();
    let o = orders(&w, &["--queue"]);
    assert!(!o.status.success(), "{}", String::from_utf8_lossy(&o.stdout));
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(
        err.contains("cake serve o/r pr/2")
            && err.contains("its effect is")
            && err.contains("nothing was queued"),
        "{err}"
    );
    let calls = std::fs::read_to_string(&w.log).unwrap();
    assert!(!calls.contains("chitin say"), "{calls}");
}

#[test]
fn a_sender_outside_senders_is_ignored_for_a_plan_order_too() {
    let w = world();
    let sha = plan_order_sha(&w);
    inbox(
        &w,
        &[serde_json::json!({"msg_id": "m1", "from": "someone", "text": format!("cake serve o/r all 2 slices plan {sha}")})],
    );
    serve(&w);
    let calls = std::fs::read_to_string(&w.log).unwrap();
    assert!(!calls.contains("chitin say"), "{calls}");
    assert!(!calls.contains("-X POST"), "{calls}");
    assert!(cake_branches_on_origin(&w).is_empty(), "{calls}");
    assert!(calls.contains("chitin ack m1 done"), "{calls}");
}

#[test]
fn signed_orders_plan_order_prints_one_line_that_signed_serve_accepts() {
    let w = world();
    let o = orders(&w, &["--plan-order"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let out = String::from_utf8(o.stdout).unwrap();
    // its one stack request, above the line on the hash; the rest as listed without it
    let listed = out;
    let one = "# o/r: stack request 1 of 1, after the last slice: makes a stack, bottom first: the pull request of pr/1, the pull request of pr/2\n";
    assert_eq!(listed.matches(one).count(), 1, "{listed}");
    let out = listed.replace(one, "");
    let lines: Vec<&str> = out.lines().collect();
    // each slice's line is followed by what its requests do; the rest as listed without those
    let does: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|l| l.contains(": opens a new pull request "))
        .collect();
    assert_eq!(does.len(), 2, "{out}");
    let labels: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|l| l.ends_with(": the new pull request: labels become exactly: cake"))
        .collect();
    assert_eq!(labels.len(), 2, "{out}");
    let lines: Vec<&str> = lines
        .into_iter()
        .filter(|l| !does.contains(l) && !labels.contains(l))
        .collect();
    assert_eq!(lines.len(), 6, "{out}");
    // what the signature causes, as comments: never an order
    assert!(
        lines[0].starts_with("# o/r: one signature serves all 2 slices of "),
        "{out}"
    );
    // each slice: its branch, what origin holds for it (asked of origin), what it is pushed as
    let commits = baked_commits(&w);
    assert_eq!(commits.len(), 2, "{commits:?}");
    assert_eq!(
        lines[1],
        format!(
            "# o/r pr/1: branch cake/pr/1, origin has none, pushed as {}: created",
            commits[0]
        )
    );
    assert_eq!(
        lines[2],
        format!(
            "# o/r pr/2: branch cake/pr/2, origin has none, pushed as {}: created",
            commits[1]
        )
    );
    // what one signature does, what it cannot do, what voids it
    assert!(
        lines[3].starts_with("# o/r: this one signature force-pushes 2 branches to origin of "),
        "{out}"
    );
    for words in [
        "(2 created, 0 unchanged, 0 replaced)",
        "may create its pull request or change that pull request's title, body and base",
        "mark it ready for review",
        "add or remove its reviewers, assignees and labels",
        "it cannot close, merge or delete a pull request or a branch",
        "it is refused, with nothing sent, if the wip pin, the plan, any commit listed above (on origin or pushed) or any request has changed",
    ] {
        assert!(lines[3].contains(words), "{words}: {out}");
    }
    let requests = whole_plan_sha(&w);
    assert!(
        lines[4].starts_with("# o/r: the sha256 below is of the text `cake plan order v3`")
            && lines[4].contains(&requests),
        "{out}"
    );
    // then the one order: the slice count and the hash of the canonical text (docs/signing.md),
    // made here by hand from the dry runs and the bake
    let text = format!(
        "cake plan order v3\n{requests}\nwip none none none {}\npr/1 cake/pr/1 none {} {}\npr/2 cake/pr/2 none {} {}\n",
        target_field(&w, "wip"),
        commits[0],
        dry_run_sha(&w, Some("pr/1")),
        commits[1],
        dry_run_sha(&w, Some("pr/2")),
    );
    let sha = cake_core::pins::sha256(&text);
    assert_eq!(lines[5], format!("cake serve o/r all 2 slices plan {sha}"));
    // --repo narrows it; --slice does not go with it
    let mine = orders(&w, &["--plan-order", "--repo", "o/r"]);
    assert_eq!(String::from_utf8(mine.stdout).unwrap(), listed);
    let other = orders(&w, &["--plan-order", "--repo", "x/y"]);
    assert!(other.status.success());
    assert!(other.stdout.is_empty());
    assert!(!orders(&w, &["--plan-order", "--slice", "pr/1"]).status.success());
    // the comment lines are not orders, and the printed line is accepted as it stands
    inbox(
        &w,
        &[
            serde_json::json!({"msg_id": "m1", "from": "bobby", "text": lines[3]}),
            serde_json::json!({"msg_id": "m2", "from": "bobby", "text": lines[5]}),
        ],
    );
    serve(&w);
    let calls = std::fs::read_to_string(&w.log).unwrap();
    assert_eq!(calls.matches("bobby not an order").count(), 1, "{calls}");
    assert!(
        calls.contains(&format!(
            "chitin say --as cake-serve bobby o/r: all 2 slices served (plan sha256 {sha})"
        )),
        "{calls}"
    );
    assert_eq!(
        cake_branches_on_origin(&w),
        "refs/heads/cake/pr/1\nrefs/heads/cake/pr/2",
        "{calls}"
    );
    // origin now has the baked commits, signed, and the listing, which asks origin, says so
    let again = plan_order_listing(&w);
    for (n, c) in [(1, &commits[0]), (2, &commits[1])] {
        let held = signed_copy_on_origin(&w, &format!("cake/pr/{n}"), c);
        assert!(
            again.contains(&format!(
                "# o/r pr/{n}: branch cake/pr/{n}, origin has {held}, pushed as {c}: unchanged\n"
            )),
            "{again}"
        );
    }
    // what origin holds is in the hash: the order just carried out is not the plan's order now
    assert_ne!(again.lines().last().unwrap(), lines[5], "{again}");
}

#[test]
fn the_listing_reads_origin_itself_so_a_branch_the_clone_never_fetched_is_not_called_new() {
    let w = world();
    // someone else pushed cake/pr/2 to origin; the clone has no remote-tracking ref for it
    let main = git(&w.work, &["rev-parse", "main"]);
    git(
        &w.work,
        &["push", "-q", "origin", &format!("{main}:refs/heads/cake/pr/2")],
    );
    git(&w.work, &["update-ref", "-d", "refs/remotes/origin/cake/pr/2"]);
    let commits = baked_commits(&w);
    let out = plan_order_listing(&w);
    assert!(
        out.contains(&format!(
            "# o/r pr/2: branch cake/pr/2, origin has {main}, pushed as {}: force-pushed, replacing what origin has\n",
            commits[1]
        )),
        "{out}"
    );
    assert!(out.contains("(1 created, 0 unchanged, 1 replaced)"), "{out}");
    // signed as listed, it replaces exactly that commit
    let line = out.lines().last().unwrap().to_string();
    inbox(
        &w,
        &[serde_json::json!({"msg_id": "m1", "from": "bobby", "text": line})],
    );
    serve(&w);
    let calls = std::fs::read_to_string(&w.log).unwrap();
    assert!(calls.contains("bobby o/r: all 2 slices served"), "{calls}");
    signed_copy_on_origin(&w, "cake/pr/2", &commits[1]);
}

#[test]
fn a_branch_that_moved_on_origin_after_the_order_was_listed_is_refused_not_overwritten() {
    let w = world();
    let line = plan_order_listing(&w).lines().last().unwrap().to_string();
    // after the listing, cake/pr/2 appears on origin
    let main = git(&w.work, &["rev-parse", "main"]);
    git(
        &w.work,
        &["push", "-q", "origin", &format!("{main}:refs/heads/cake/pr/2")],
    );
    inbox(
        &w,
        &[serde_json::json!({"msg_id": "m1", "from": "bobby", "text": line})],
    );
    serve(&w);
    let calls = std::fs::read_to_string(&w.log).unwrap();
    assert!(!calls.contains("-X POST"), "{calls}");
    assert!(calls.contains("bobby o/r: nothing was sent: "), "{calls}");
    // nothing was pushed: pr/1 is not on origin and pr/2 is what the other push left
    assert_eq!(cake_branches_on_origin(&w), "refs/heads/cake/pr/2", "{calls}");
    assert_eq!(
        git(&w.origin, &["rev-parse", "refs/heads/cake/pr/2"]),
        main,
        "{calls}"
    );
}

#[test]
fn a_plan_base_moved_after_the_first_slice_was_sent_stops_the_second_and_does_not_push_it() {
    let w = world();
    let sha = plan_order_sha(&w);
    let was = git(&w.work, &["rev-parse", "main"]);
    let moved = git(&w.work, &["commit-tree", "-p", "main", "-m", "moved", "main^{tree}"]);
    when_a_pull_is_created(
        &w,
        &format!("git -C '{}' update-ref refs/heads/main {moved}", w.work.display()),
    );
    inbox(
        &w,
        &[serde_json::json!({"msg_id": "m1", "from": "bobby", "text": format!("cake serve o/r all 2 slices plan {sha}")})],
    );
    serve(&w);
    let calls = std::fs::read_to_string(&w.log).unwrap();
    // the base did move under the order
    assert_ne!(was, moved);
    assert_eq!(git(&w.work, &["rev-parse", "main"]), moved, "{calls}");
    // slice 1 went out as signed; slice 2 was refused: its branch is not on origin, no pull request
    assert_eq!(cake_branches_on_origin(&w), "refs/heads/cake/pr/1", "{calls}");
    assert_eq!(
        calls.matches("gh api -X POST repos/o/r/pulls").count(),
        1,
        "{calls}"
    );
    assert!(
        calls.contains(&format!(
            "chitin say --as cake-serve bobby o/r: stopped: 1 of 2 slices served (plan sha256 {sha})\npr/1: served https://github.com/o/r/pull/7\npr/2: failed: "
        )),
        "{calls}"
    );
    assert!(
        calls.contains("its branch cake/pr/2 was not pushed; the slices after it were not tried"),
        "{calls}"
    );
}

#[test]
fn the_plan_is_the_one_committed_in_the_pinned_wip_and_no_file_on_disk_changes_it() {
    let w = world();
    let plan = target_field(&w, "plan");
    let before = plan_order_listing(&w);
    let sha = plan_order_sha(&w);
    assert!(before.contains("all 2 slices of cake/live/pr.toml from wip "), "{before}");
    std::fs::write(w.state.parent().unwrap().join("unpinned"), "").unwrap();
    let text = std::fs::read_to_string(&plan).unwrap();
    let people = text.replace("id='pr/1'\n", "id='pr/1'\nreviewers=['ann']\n");
    assert_ne!(people, text);
    // a plan edited on disk and not committed: the order is the same to the byte, nobody is asked
    std::fs::write(&plan, &people).unwrap();
    assert_eq!(plan_order_listing(&w), before);
    let one = String::from_utf8(orders(&w, &["--slice", "pr/1"]).stdout).unwrap();
    assert!(!one.contains("ann"), "{one}");
    // and no plan there at all, while the order is carried out: both slices go out as signed
    std::fs::write(&plan, &text).unwrap();
    when_a_pull_is_created(&w, &format!("rm -f '{plan}'"));
    inbox(
        &w,
        &[serde_json::json!({"msg_id": "m1", "from": "bobby", "text": format!("cake serve o/r all 2 slices plan {sha}")})],
    );
    serve(&w);
    let calls = std::fs::read_to_string(&w.log).unwrap();
    assert!(!Path::new(&plan).exists(), "{calls}");
    assert!(calls.contains("o/r: all 2 slices served"), "{calls}");
}

#[test]
fn a_plan_outside_the_pinned_wip_gets_no_order_and_sends_nothing() {
    let w = world();
    let targets = std::fs::read_to_string(&w.targets).unwrap();
    let sha = plan_sha(&w);
    let wip = target_field(&w, "wip");
    let host = target_field(&w, "plan");
    let plan = |p: &str| targets.replace(&format!("plan = '{PLAN}'"), &format!("plan = '{p}'"));
    for (i, (text, why)) in [
        (plan(&host), "is not a path inside the wip"),
        (plan("../work/cake/live/pr.toml"), "is not a path inside the wip"),
        (plan("cake/live/other.toml"), "cannot be read from the pinned wip"),
        (targets.replace(&wip, "wip"), "is not a full commit id"),
    ]
    .into_iter()
    .enumerate()
    {
        assert_ne!(text, targets);
        std::fs::write(&w.targets, &text).unwrap();
        for extra in [&[][..], &["--plan-order"][..]] {
            let o = orders(&w, extra);
            let out = String::from_utf8(o.stdout).unwrap();
            assert!(!o.status.success() && out.contains(why), "{why}: {out}");
            assert!(out.lines().all(|l| l.starts_with('#')), "no line to queue: {out}");
        }
        inbox(
            &w,
            &[serde_json::json!({"msg_id": format!("m{i}"), "from": "bobby", "text": format!("cake serve o/r pr/1 plan {sha}")})],
        );
        serve(&w);
        let calls = std::fs::read_to_string(&w.log).unwrap();
        assert!(calls.contains("bobby pr/1: nothing was sent: ") && calls.contains(why), "{why}: {calls}");
        assert!(!calls.contains("-X POST"), "{calls}");
        assert!(cake_branches_on_origin(&w).is_empty(), "{calls}");
    }
    // a target that names no plan has cake's live one
    std::fs::write(&w.targets, targets.replace(&format!("plan = '{PLAN}'\n"), "")).unwrap();
    assert_eq!(plan_sha(&w), sha);
}

#[test]
fn the_plan_order_hash_changes_with_a_slices_content_when_every_title_and_body_is_the_same() {
    let w = world();
    let before = plan_order_listing(&w);
    let requests = whole_plan_sha(&w);
    let commits = baked_commits(&w);
    // the same wip commit but for the content of pr/2's file: same paths, same line counts, same
    // message, same author and committer and dates, so every title and body is the same
    let wip = git(&w.work, &["rev-parse", "wip"]);
    let date = git(&w.work, &["log", "-1", "--format=%cd", "--date=raw", "wip"]);
    std::fs::write(w.work.join("b.txt"), "c\n").unwrap();
    git(&w.work, &["add", "-A"]);
    let o = Command::new("git")
        .arg("-C")
        .arg(&w.work)
        .env("GIT_COMMITTER_DATE", &date)
        .args(["commit", "-q", "--amend", "--no-edit"])
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let wip2 = git(&w.work, &["rev-parse", "wip"]);
    assert_ne!(wip, wip2);
    let t = std::fs::read_to_string(&w.targets).unwrap();
    std::fs::write(&w.targets, t.replace(&wip, &wip2)).unwrap();
    // the requests are byte for byte the same: the request hash alone cannot tell the two apart
    assert_eq!(whole_plan_sha(&w), requests);
    // pr/1 bakes to the same commit, pr/2 to another, and the order's hash is another
    let after = plan_order_listing(&w);
    let commits2 = baked_commits(&w);
    assert_eq!(commits2[0], commits[0]);
    assert_ne!(commits2[1], commits[1]);
    let (old, new) = (
        before.lines().last().unwrap().to_string(),
        after.lines().last().unwrap().to_string(),
    );
    assert!(new.starts_with("cake serve o/r all 2 slices plan "), "{after}");
    assert_ne!(old, new);
    // and the order signed for the other content sends nothing
    inbox(
        &w,
        &[serde_json::json!({"msg_id": "m1", "from": "bobby", "text": old})],
    );
    serve(&w);
    let calls = std::fs::read_to_string(&w.log).unwrap();
    assert!(!calls.contains("-X POST"), "{calls}");
    assert!(cake_branches_on_origin(&w).is_empty(), "{calls}");
    assert!(calls.contains("bobby o/r: nothing was sent: "), "{calls}");
}

#[test]
fn an_order_that_changes_a_pull_request_already_ready_calls_it_out() {
    let w = world();
    stacked_on_github(&w);
    // #7 is ready, #8 is a draft
    let f = w.state.parent().unwrap().join("pull-8.json");
    let mut v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
    v[0]["draft"] = serde_json::json!(true);
    std::fs::write(&f, v.to_string()).unwrap();
    for extra in [&[][..], &["--plan-order"][..]] {
        let out = String::from_utf8(orders(&w, extra).stdout).unwrap();
        let lines: Vec<&str> = out.lines().collect();
        let at = lines
            .iter()
            .position(|l| l.starts_with("# o/r pr/1: branch "))
            .unwrap();
        assert_eq!(
            lines[at + 1],
            "# o/r pr/1: ALREADY READY FOR REVIEW: #7 is not a draft, and this changes it",
            "{out}"
        );
        assert_eq!(out.matches("ALREADY READY").count(), 1, "{out}");
        assert!(out.contains("# o/r pr/2: makes its pull request ready for review"), "{out}");
        assert_eq!(lines.last().unwrap().split(' ').next(), Some("cake"), "{out}");
    }
    // the hash covers it: an order signed while #7 was a draft sends nothing once it is ready
    let f = w.state.parent().unwrap().join("pull-7.json");
    let text = std::fs::read_to_string(&f).unwrap();
    let mut v: serde_json::Value = serde_json::from_str(&text).unwrap();
    v[0]["draft"] = serde_json::json!(true);
    std::fs::write(&f, v.to_string()).unwrap();
    let sha = plan_sha(&w);
    std::fs::write(&f, text).unwrap();
    inbox(
        &w,
        &[serde_json::json!({"msg_id": "m1", "from": "bobby", "text": format!("cake serve o/r pr/1 plan {sha}")})],
    );
    serve(&w);
    let calls = std::fs::read_to_string(&w.log).unwrap();
    assert!(calls.contains("the plan changed since it was approved"), "{calls}");
    assert!(!calls.contains("-X PATCH"), "{calls}");
}

#[test]
fn a_plan_that_cannot_be_served_whole_gets_no_plan_order() {
    let w = world();
    let sha = whole_plan_sha(&w);
    let plan = target_field(&w, "plan");
    let text = std::fs::read_to_string(&plan).unwrap();
    std::fs::write(&plan, text.replace("base='main'", "base='gh/main'")).unwrap();
    let o = orders(&w, &["--plan-order"]);
    assert!(!o.status.success());
    let out = String::from_utf8(o.stdout).unwrap();
    assert!(
        out.starts_with("# o/r: the plan's base `gh/main` does not resolve in the serving clone"),
        "{out}"
    );
    assert!(out.lines().all(|l| l.starts_with('#')), "no line to queue: {out}");
    // and a signed plan order for it sends nothing, saying why
    inbox(
        &w,
        &[serde_json::json!({"msg_id": "m1", "from": "bobby", "text": format!("cake serve o/r all 2 slices plan {sha}")})],
    );
    serve(&w);
    let calls = std::fs::read_to_string(&w.log).unwrap();
    assert!(!calls.contains("-X POST"), "{calls}");
    assert!(cake_branches_on_origin(&w).is_empty(), "{calls}");
    assert!(
        calls.contains("chitin say --as cake-serve bobby o/r: nothing was sent: the plan's base `gh/main` does not resolve"),
        "{calls}"
    );
}

#[test]
fn a_plan_order_lists_every_stack_request_on_its_own_line() {
    let w = world();
    stacked_on_github(&w);
    let out = plan_order_listing(&w);
    let each: Vec<&str> = out.lines().filter(|l| l.contains("stack request")).collect();
    assert_eq!(
        each,
        [
            "# o/r: stack request 1 of 2, before the first slice: takes stack #384 (holding #8 #7) apart",
            "# o/r: stack request 2 of 2, after the last slice: makes a stack, bottom first: #7, #8",
        ],
        "{out}"
    );
    // above the order
    assert!(out.lines().last().unwrap().starts_with("cake serve "), "{out}");
}

/// The targets serve from a fresh clone of origin, which has main and not the wip; the wip is on a
/// box (a bare repository) at `wip/x`, which holds the work tree's `on_box`, and the target names
/// the box by `url` (its path when `None`).
fn served_from_a_box(w: &World, on_box: &str, url: Option<&str>) -> std::path::PathBuf {
    let root = w.state.parent().unwrap();
    let serving = root.join("serving");
    // `-b main`: the bare origin's HEAD names git's default branch, which is `master` where
    // init.defaultBranch is unset (CI's runner); without it the clone has no local `main`, and
    // the plan's base check refuses the plan before anything is fetched from the box
    git(
        root,
        &[
            "clone",
            "-q",
            "-b",
            "main",
            w.origin.to_str().unwrap(),
            serving.to_str().unwrap(),
        ],
    );
    git(&serving, &["config", "user.email", "t@t"]);
    git(&serving, &["config", "user.name", "t"]);
    // the serving clone signs what it serves with the world's throwaway approver key
    for k in [
        "commit.gpgsign",
        "gpg.format",
        "user.signingkey",
        "gpg.ssh.allowedSignersFile",
    ] {
        let v = git(&w.work, &["config", k]);
        git(&serving, &["config", k, &v]);
    }
    let the_box = root.join("box.git");
    git(root, &["init", "-q", "--bare", the_box.to_str().unwrap()]);
    git(
        &w.work,
        &[
            "push",
            "-q",
            the_box.to_str().unwrap(),
            &format!("{on_box}:refs/heads/wip/x"),
        ],
    );
    let url = url.map_or_else(|| the_box.display().to_string(), str::to_string);
    let t = std::fs::read_to_string(&w.targets).unwrap();
    let t = t.replace(
        &format!("clone = '{}'", w.work.display()),
        &format!("clone = '{}'", serving.display()),
    );
    std::fs::write(
        &w.targets,
        format!("{t}box = {{ url = '{url}', branch = 'wip/x' }}\n"),
    )
    .unwrap();
    serving
}

fn has_commit(dir: &Path, id: &str) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["cat-file", "-e", &format!("{id}^{{commit}}")])
        .status()
        .unwrap()
        .success()
}

#[test]
fn a_wip_only_on_a_box_is_fetched_held_to_the_pin_and_served() {
    let w = world();
    let wip = target_field(&w, "wip");
    let serving = served_from_a_box(&w, "wip", None);
    assert!(!has_commit(&serving, &wip));
    let line = plan_order_listing(&w).lines().last().unwrap().to_string();
    assert!(line.starts_with("cake serve o/r all 2 slices plan "), "{line}");
    // fetched into cake's own ref, exactly the pinned commit; no branch made, nothing sent to the box
    assert_eq!(git(&serving, &["rev-parse", "refs/cake/box/wip/x"]), wip);
    assert!(git(&serving, &["for-each-ref", "refs/heads/wip"]).is_empty());
    let the_box = w.state.parent().unwrap().join("box.git");
    assert_eq!(git(&the_box, &["rev-parse", "wip/x"]), wip);
    inbox(
        &w,
        &[serde_json::json!({"msg_id": "m1", "from": "bobby", "text": line})],
    );
    serve(&w);
    let calls = std::fs::read_to_string(&w.log).unwrap();
    assert!(calls.contains("bobby o/r: all 2 slices served"), "{calls}");
    assert_eq!(
        cake_branches_on_origin(&w),
        "refs/heads/cake/pr/1\nrefs/heads/cake/pr/2",
        "{calls}"
    );
}

#[test]
fn a_box_whose_wip_is_not_the_pinned_commit_gets_no_order_and_sends_nothing() {
    let w = world();
    let main = git(&w.work, &["rev-parse", "main"]);
    served_from_a_box(&w, "main", None);
    let o = orders(&w, &["--plan-order"]);
    assert!(!o.status.success());
    let out = String::from_utf8(o.stdout).unwrap();
    assert!(
        out.contains(&format!("holds {main} for \"wip/x\", not the pinned wip")),
        "{out}"
    );
    assert!(!out.lines().any(|l| l.starts_with("cake serve")), "{out}");
    // an order for it is refused before anything is pushed
    inbox(
        &w,
        &[serde_json::json!({"msg_id": "m1", "from": "bobby", "text": format!("cake serve o/r all 2 slices plan {}", "a".repeat(64))})],
    );
    serve(&w);
    let calls = std::fs::read_to_string(&w.log).unwrap();
    assert!(calls.contains("bobby o/r: nothing was sent: "), "{calls}");
    assert!(!calls.contains("-X POST"), "{calls}");
    assert!(cake_branches_on_origin(&w).is_empty(), "{calls}");
}

#[test]
fn a_box_url_that_reads_as_an_option_is_never_fetched() {
    let w = world();
    let serving = served_from_a_box(&w, "wip", Some("-uX"));
    let out = String::from_utf8(orders(&w, &["--plan-order"]).stdout).unwrap();
    assert!(out.contains("box url \"-uX\" is not a repository to fetch from"), "{out}");
    assert!(!out.lines().any(|l| l.starts_with("cake serve")), "{out}");
    assert!(git(&serving, &["for-each-ref", "refs/cake"]).is_empty());
}

/// A line `signed::parse` could take for an order: its first two words are `cake serve`.
fn reads_as_an_order(l: &str) -> bool {
    l.split_whitespace().take(2).eq(["cake", "serve"])
}

/// `signed-orders --plan-order` with `bin` first on PATH and `GIT_ALLOW_PROTOCOL` inherited as
/// allowing everything: the fetch must set its own.
fn orders_with_path(w: &World, bin: &Path) -> String {
    pin_the_plan(w);
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default());
    let o = Command::new(env!("CARGO_BIN_EXE_cake"))
        .current_dir(&w.work)
        .env("XDG_STATE_HOME", concat!(env!("CARGO_TARGET_TMPDIR"), "/xdg-state"))
        .env("CAKE_GH", &w.gh)
        .env("CAKE_CHITIN", &w.chitin)
        .env("PATH", path)
        .env("GIT_ALLOW_PROTOCOL", "ext:pwn:file:ssh:https")
        .args(["signed-orders", "--targets", w.targets.to_str().unwrap(), "--plan-order"])
        .output()
        .unwrap();
    assert!(!o.status.success());
    String::from_utf8(o.stdout).unwrap()
}

#[test]
fn a_box_url_that_runs_a_command_or_a_helper_is_refused_and_runs_nothing() {
    let w = world();
    let root = w.state.parent().unwrap().to_path_buf();
    let bin = root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let ran = root.join("ran");
    // ext:: runs the command it names; `pwn::<address>` runs git-remote-pwn from PATH
    for cmd in ["run-me", "git-remote-pwn"] {
        script(
            &bin.join(cmd),
            &format!("#!/bin/sh\necho {cmd} >> '{}'\nexit 1\n", ran.display()),
        );
    }
    let ext = format!("ext::{}", bin.join("run-me").display());
    for url in [ext.as_str(), "pwn::somewhere"] {
        let w = world();
        let serving = served_from_a_box(&w, "wip", Some(url));
        let out = orders_with_path(&w, &bin);
        assert!(!out.lines().any(reads_as_an_order), "{url}: {out}");
        assert!(out.contains("not allowed"), "{url}: {out}");
        assert!(git(&serving, &["for-each-ref", "refs/cake"]).is_empty(), "{url}");
    }
    assert!(!ran.exists(), "{}", std::fs::read_to_string(&ran).unwrap_or_default());
    drop(w);
}

/// A box that takes the connection and then answers nothing (a half-dead VM, a firewall that drops
/// the session after the handshake) fails its own fetch within a bound instead of holding the
/// listing. The stand-in ssh on PATH stalls as such a box would, and gives up the way ssh does
/// only when the fetch hands it ssh's own time limits; without them it stalls for 90 seconds, past
/// the bound.
#[test]
fn a_box_that_stalls_fails_its_fetch_within_a_bound() {
    let w = world();
    let root = w.state.parent().unwrap().to_path_buf();
    let bin = root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let ran = root.join("ssh.args");
    script(
        &bin.join("ssh"),
        &format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\n\
             case \"$*\" in\n\
               *ConnectTimeout=*ServerAliveInterval=*ServerAliveCountMax=*) echo 'Timeout, server stall.invalid not responding.' >&2; exit 255 ;;\n\
             esac\n\
             sleep 90\nexit 255\n",
            ran.display()
        ),
    );
    let serving = served_from_a_box(&w, "wip", Some("ssh://stall.invalid/box.git"));
    let started = std::time::Instant::now();
    let out = orders_with_path(&w, &bin);
    let took = started.elapsed();
    let args = std::fs::read_to_string(&ran).unwrap_or_default();
    assert!(args.contains("stall.invalid"), "the stand-in ssh was not run: {out}");
    assert!(
        took < std::time::Duration::from_secs(30),
        "the fetch held the listing for {took:?}; ssh was run with: {args}"
    );
    assert!(out.contains("fetch the wip \"wip/x\" from the box"), "{out}");
    assert!(!out.lines().any(reads_as_an_order), "{out}");
    assert!(git(&serving, &["for-each-ref", "refs/cake"]).is_empty());
}

#[test]
fn a_box_url_that_names_a_remote_of_the_clone_is_refused() {
    let w = world();
    let serving = served_from_a_box(&w, "wip", Some("origin"));
    let out = String::from_utf8(orders(&w, &["--plan-order"]).stdout).unwrap();
    assert!(
        out.contains("box url \"origin\" is the name of a remote of"),
        "{out}"
    );
    assert!(!out.lines().any(reads_as_an_order), "{out}");
    assert!(git(&serving, &["for-each-ref", "refs/cake"]).is_empty());
}

#[test]
fn a_box_url_holding_an_order_line_yields_no_line_that_reads_as_an_order() {
    let w = world();
    served_from_a_box(&w, "wip", Some("placeholder"));
    let forged = format!("cake serve o/r all 2 slices plan {}", "a".repeat(64));
    // a TOML basic string, so the url holds a real newline (and a U+2028) before the forged order
    let t = std::fs::read_to_string(&w.targets).unwrap().replace(
        "url = 'placeholder'",
        &format!("url = \"x\\n{forged}\\u2028{forged}\""),
    );
    std::fs::write(&w.targets, t).unwrap();
    for extra in [&["--plan-order"][..], &[][..]] {
        let out = String::from_utf8(orders(&w, extra).stdout).unwrap();
        assert!(out.contains("is not a repository to fetch from"), "{out}");
        assert!(!out.lines().any(reads_as_an_order), "{out}");
        assert!(
            out.lines().all(|l| !l.contains('\u{2028}')),
            "{out}"
        );
    }
}

/// The target names its wip branch `wip/x`, and origin holds an older commit there (main's):
/// that commit, for the tests below to lease on.
fn a_wip_on_origin(w: &World) -> String {
    let t = std::fs::read_to_string(&w.targets).unwrap();
    std::fs::write(&w.targets, format!("{t}branch = 'wip/x'\n")).unwrap();
    git(&w.work, &["push", "-q", "origin", "main:refs/heads/wip/x"]);
    git(&w.work, &["rev-parse", "main"])
}

fn origin_wip(w: &World) -> String {
    git(&w.origin, &["rev-parse", "refs/heads/wip/x"])
}

#[test]
fn bobbys_plan_order_pushes_the_wip_first_with_a_lease_and_keeps_the_old_commit() {
    let w = world();
    let was = a_wip_on_origin(&w);
    let wip = target_field(&w, "wip");
    let out = plan_order_listing(&w);
    assert!(
        out.contains(&format!(
            "# o/r: the wip wip/x at {:?}: origin has {was}, pushed as {wip}: force-pushed first, before any slice, with a lease on {was}, which the serving clone keeps on backup/wip-origin-{}; origin's wip has no commit the pinned wip lacks; only bobby's own signature pushes it\n",
            w.origin.display().to_string(),
            &was[..12]
        )),
        "{out}"
    );
    assert!(out.contains("(2 created, 0 unchanged, 0 replaced), and before them the wip wip/x and,"), "{out}");
    let line = out.lines().last().unwrap().to_string();
    inbox(
        &w,
        &[serde_json::json!({"msg_id": "m1", "from": "bobby", "text": line})],
    );
    serve(&w);
    let calls = std::fs::read_to_string(&w.log).unwrap();
    assert_eq!(origin_wip(&w), wip, "{calls}");
    // the old commit is kept, and every slice was served after the wip
    let backup = format!("refs/heads/backup/wip-origin-{}", &was[..12]);
    assert_eq!(git(&w.work, &["rev-parse", &backup]), was, "{calls}");
    let pushed = calls
        .find(&format!("wip: wip/x pushed, {was} -> {wip}"))
        .unwrap_or_else(|| panic!("{calls}"));
    let first = calls.find("pr/1: served").unwrap_or_else(|| panic!("{calls}"));
    assert!(calls.contains("bobby o/r: all 2 slices served"), "{calls}");
    assert!(pushed < first, "{calls}");
    assert_eq!(
        cake_branches_on_origin(&w),
        "refs/heads/cake/pr/1\nrefs/heads/cake/pr/2",
        "{calls}"
    );
}

#[test]
fn a_wip_that_moved_on_origin_after_the_listing_refuses_the_whole_order() {
    let w = world();
    a_wip_on_origin(&w);
    let line = plan_order_listing(&w).lines().last().unwrap().to_string();
    // after the listing, someone pushes the wip on origin
    let moved = git(&w.work, &["commit-tree", "-p", "main", "-m", "moved", "main^{tree}"]);
    git(&w.work, &["push", "-q", "origin", &format!("{moved}:refs/heads/wip/x")]);
    inbox(
        &w,
        &[serde_json::json!({"msg_id": "m1", "from": "bobby", "text": line})],
    );
    serve(&w);
    let calls = std::fs::read_to_string(&w.log).unwrap();
    assert!(calls.contains("bobby o/r: nothing was sent: "), "{calls}");
    assert!(!calls.contains("-X POST"), "{calls}");
    assert_eq!(origin_wip(&w), moved, "{calls}");
    assert!(cake_branches_on_origin(&w).is_empty(), "{calls}");
}

#[test]
fn a_listed_fleet_sender_cannot_push_the_wip() {
    let w = world();
    let was = a_wip_on_origin(&w);
    let t = std::fs::read_to_string(&w.targets).unwrap();
    std::fs::write(&w.targets, format!("senders = ['bobby', 'fleet']\n{t}")).unwrap();
    let line = plan_order_listing(&w).lines().last().unwrap().to_string();
    inbox(
        &w,
        &[serde_json::json!({"msg_id": "m1", "from": "fleet", "text": line})],
    );
    serve(&w);
    let calls = std::fs::read_to_string(&w.log).unwrap();
    assert!(
        calls.contains("fleet o/r: nothing was sent: the order pushes the wip wip/x, and only bobby's own signature pushes a wip"),
        "{calls}"
    );
    assert!(!calls.contains("-X POST"), "{calls}");
    assert_eq!(origin_wip(&w), was, "{calls}");
    assert!(cake_branches_on_origin(&w).is_empty(), "{calls}");
}

#[test]
fn a_wip_origin_already_has_is_not_pushed_and_the_order_serves_as_before() {
    let w = world();
    a_wip_on_origin(&w);
    let wip = target_field(&w, "wip");
    git(&w.work, &["push", "-q", "-f", "origin", &format!("{wip}:refs/heads/wip/x")]);
    let out = plan_order_listing(&w);
    assert!(
        out.contains(&format!("# o/r: the wip wip/x: origin already has {wip}, the pinned wip: not pushed\n")),
        "{out}"
    );
    assert!(!out.contains("and before them the wip"), "{out}");
    let line = out.lines().last().unwrap().to_string();
    // a fleet sender may order it: no wip is pushed
    let t = std::fs::read_to_string(&w.targets).unwrap();
    std::fs::write(&w.targets, format!("senders = ['bobby', 'fleet']\n{t}")).unwrap();
    inbox(
        &w,
        &[serde_json::json!({"msg_id": "m1", "from": "fleet", "text": line})],
    );
    serve(&w);
    let calls = std::fs::read_to_string(&w.log).unwrap();
    assert!(calls.contains("fleet o/r: all 2 slices served"), "{calls}");
    assert!(!calls.contains("wip: wip/x pushed"), "{calls}");
    assert_eq!(origin_wip(&w), wip, "{calls}");
    assert!(
        git(&w.work, &["for-each-ref", "--format=%(refname)", "refs/heads/backup"]).is_empty(),
        "{calls}"
    );
}

/// `signed-orders --plan-order` when it gives no order: it exits nonzero, and every line is `# `.
fn no_plan_order(w: &World) -> String {
    let o = orders(w, &["--plan-order"]);
    let out = String::from_utf8(o.stdout).unwrap();
    assert!(!o.status.success(), "{out}");
    assert!(out.lines().all(|l| l.starts_with("# ")), "{out}");
    out
}

#[test]
fn a_wip_branch_that_is_a_trunk_gets_no_order() {
    let w = world();
    let was = a_wip_on_origin(&w);
    // the clone's origin/HEAD names the wip: it is a trunk here
    git(
        &w.work,
        &["symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/wip/x"],
    );
    let out = no_plan_order(&w);
    assert!(out.contains("is a trunk"), "{out}");
    git(&w.work, &["symbolic-ref", "-d", "refs/remotes/origin/HEAD"]);
    // GitHub names the wip its default branch: a trunk too
    let body = std::fs::read_to_string(&w.gh).unwrap();
    let main = "\"default_branch\":\"main\"";
    assert!(body.contains(main), "{body}");
    script(&w.gh, &body.replace(main, "\"default_branch\":\"wip/x\""));
    let out = no_plan_order(&w);
    assert!(out.contains("is a trunk"), "{out}");
    assert_eq!(origin_wip(&w), was);
    assert!(cake_branches_on_origin(&w).is_empty());
    // nothing was written, no backup either
    assert!(git(&w.work, &["for-each-ref", "--format=%(refname)", "refs/heads/backup"]).is_empty());
}

/// Origin's wip/x gets a commit the pinned wip lacks (on top of main, an empty change), made in
/// the clone and pushed there. That commit.
fn origin_wip_gains_a_commit(w: &World) -> String {
    let theirs = git(&w.work, &["commit-tree", "-p", "main", "-m", "theirs", "main^{tree}"]);
    git(&w.work, &["push", "-q", "origin", &format!("{theirs}:refs/heads/wip/x")]);
    theirs
}

#[test]
fn a_push_that_drops_origins_commits_needs_a_stood_backup_that_keeps_them() {
    let w = world();
    a_wip_on_origin(&w);
    let theirs = origin_wip_gains_a_commit(&w);
    // nothing keeps origin's commit: no order
    let out = no_plan_order(&w);
    assert!(out.contains("has 1 commit(s) the pinned wip"), "{out}");
    assert!(out.contains("no backup/wip-* branch"), "{out}");
    // a stood backup keeps it: the order is listed, and says what the push drops
    git(&w.work, &["branch", "backup/wip-t", &theirs]);
    let out = plan_order_listing(&w);
    assert!(
        out.contains("origin's wip has 1 commit(s) the pinned wip lacks, which the push drops from the branch; backup/wip-t already keeps them"),
        "{out}"
    );
    let line = out.lines().last().unwrap().to_string();
    assert!(line.starts_with("cake serve o/r all 2 slices plan "), "{out}");
    // the same rule when it is carried out: the backup is gone (moved aside), nothing is sent
    git(&w.work, &["update-ref", "refs/kept/wip-t", "refs/heads/backup/wip-t"]);
    git(&w.work, &["update-ref", "-d", "refs/heads/backup/wip-t"]);
    inbox(
        &w,
        &[serde_json::json!({"msg_id": "m1", "from": "bobby", "text": line})],
    );
    serve(&w);
    let calls = std::fs::read_to_string(&w.log).unwrap();
    assert!(calls.contains("bobby o/r: nothing was sent: "), "{calls}");
    assert!(calls.contains("no backup/wip-* branch"), "{calls}");
    assert!(!calls.contains("-X POST"), "{calls}");
    assert_eq!(origin_wip(&w), theirs, "{calls}");
    assert!(cake_branches_on_origin(&w).is_empty(), "{calls}");
}

#[test]
fn a_wip_whose_remote_pushes_elsewhere_gets_no_order() {
    let w = world();
    a_wip_on_origin(&w);
    let other = w.origin.with_file_name("other.git");
    git(
        w.origin.parent().unwrap(),
        &["init", "-q", "--bare", other.to_str().unwrap()],
    );
    git(
        &w.work,
        &["remote", "set-url", "--push", "origin", other.to_str().unwrap()],
    );
    let out = no_plan_order(&w);
    assert!(out.contains("exactly the one URL"), "{out}");
    // the URL is in what is hashed: the same push to another origin is another order
    git(&w.work, &["config", "--unset-all", "remote.origin.pushurl"]);
    let here = plan_order_sha(&w);
    // the same repository by another URL
    let url = format!("file://{}", w.origin.display());
    git(&w.work, &["remote", "set-url", "origin", &url]);
    let out = plan_order_listing(&w);
    assert!(out.contains(&format!("at {url:?}")), "{out}");
    assert_ne!(plan_order_sha(&w), here, "{out}");
}

#[test]
fn a_push_the_lease_refuses_at_carry_out_sends_nothing_and_origin_keeps_theirs() {
    let w = world();
    a_wip_on_origin(&w);
    let line = plan_order_listing(&w).lines().last().unwrap().to_string();
    // someone else's commit, on origin under another branch
    let theirs = git(&w.work, &["commit-tree", "-p", "main", "-m", "theirs", "main^{tree}"]);
    git(&w.work, &["push", "-q", "origin", &format!("{theirs}:refs/heads/other")]);
    // the race: the hash matches and origin was fetched and checked, then, as git sends, origin's
    // wip moves. A pre-push hook in the serving clone runs exactly then.
    script(
        &w.work.join(".git/hooks/pre-push"),
        &format!(
            "#!/bin/sh\ngit --git-dir='{}' update-ref refs/heads/wip/x {theirs}\nexit 0\n",
            w.origin.display()
        ),
    );
    inbox(
        &w,
        &[serde_json::json!({"msg_id": "m1", "from": "bobby", "text": line})],
    );
    serve(&w);
    let calls = std::fs::read_to_string(&w.log).unwrap();
    assert!(calls.contains("bobby o/r: nothing was sent: "), "{calls}");
    assert!(!calls.contains("-X POST"), "{calls}");
    assert_eq!(origin_wip(&w), theirs, "origin keeps the commit pushed in the race: {calls}");
    assert!(cake_branches_on_origin(&w).is_empty(), "{calls}");
}

/// In `w`'s clone: a pull request's branch `pr/x` (one commit on main) on origin, then main moves
/// (on origin too) and `cake stand --merge` stands pr/x on it locally. Returns (origin's pr/x, the
/// stood pr/x).
fn stood_pr_branch(w: &World) -> (String, String) {
    git(&w.work, &["checkout", "-qb", "pr/x", "main"]);
    std::fs::write(w.work.join("f.txt"), "f\n").unwrap();
    git(&w.work, &["add", "f.txt"]);
    git(&w.work, &["commit", "-qm", "pr: f"]);
    git(&w.work, &["push", "-q", "origin", "pr/x"]);
    let old = git(&w.work, &["rev-parse", "pr/x"]);
    git(&w.work, &["checkout", "-q", "main"]);
    std::fs::write(w.work.join("d.txt"), "d\n").unwrap();
    git(&w.work, &["add", "d.txt"]);
    git(&w.work, &["commit", "-qm", "main: d"]);
    git(&w.work, &["push", "-q", "origin", "main"]);
    git(&w.work, &["checkout", "-q", "wip"]);
    let o = cake(
        w,
        &[
            "stand", "--merge", "--repo", ".", "--wip", "pr/x", "--onto", "main", "--apply",
            "--now", "1795953600",
        ],
    );
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let new = git(&w.work, &["rev-parse", "pr/x"]);
    assert_eq!(git(&w.work, &["rev-parse", "pr/x^1"]), old);
    (old, new)
}

/// Serve once, and return only what that pass added to the log (its calls and its replies).
fn served_lines(w: &World) -> String {
    let seen = std::fs::read_to_string(&w.log).map(|s| s.len()).unwrap_or(0);
    serve(w);
    std::fs::read_to_string(&w.log).unwrap()[seen..].to_string()
}

/// `cake stand <repo> <branch> <old> <new>` from bobby: every check passes, so origin's pr/x
/// moves from old to new by one leased push, and he gets the reply. The same order from a sender
/// `senders` lists, who is not bobby, sends nothing: only his signature pushes a stood branch.
#[test]
fn bobbys_stand_order_pushes_the_stood_branch_and_no_other_sender_can() {
    let w = world();
    let (old, new) = stood_pr_branch(&w);
    let t = std::fs::read_to_string(&w.targets).unwrap();
    std::fs::write(&w.targets, format!("senders = ['bobby', 'claude-break-glass']\n{t}")).unwrap();
    let order = format!("cake stand o/r pr/x {old} {new}");
    inbox(
        &w,
        &[serde_json::json!({"msg_id": "m1", "from": "claude-break-glass", "text": order})],
    );
    serve(&w);
    let calls = std::fs::read_to_string(&w.log).unwrap();
    assert!(calls.contains("only bobby's own signature"), "{calls}");
    assert!(calls.contains("chitin ack m1 done"), "{calls}");
    assert_eq!(git(&w.origin, &["rev-parse", "refs/heads/pr/x"]), old, "nothing was sent");

    // a sender `senders` does not list is answered too, before the senders gate: nothing was sent
    inbox(
        &w,
        &[serde_json::json!({"msg_id": "m1b", "from": "mallory", "text": order})],
    );
    serve(&w);
    let calls = std::fs::read_to_string(&w.log).unwrap();
    assert!(
        calls.contains("chitin say --as cake-serve mallory o/r pr/x: nothing was sent"),
        "{calls}"
    );
    assert!(calls.contains("chitin ack m1b done"), "{calls}");
    assert_eq!(git(&w.origin, &["rev-parse", "refs/heads/pr/x"]), old, "nothing was sent");

    // bobby's, naming the repository in another case (GitHub's names are case-insensitive)
    inbox(
        &w,
        &[serde_json::json!({"msg_id": "m2", "from": "bobby", "text": format!("cake stand O/R pr/x {old} {new}")})],
    );
    serve(&w);
    let calls = std::fs::read_to_string(&w.log).unwrap();
    assert_eq!(git(&w.origin, &["rev-parse", "refs/heads/pr/x"]), new, "{calls}");
    assert!(
        calls.contains(&format!(
            "chitin say --as cake-serve bobby O/R pr/x: pushed {old} -> {new} (a fast-forward)"
        )),
        "{calls}"
    );
    assert!(calls.contains("chitin ack m2 done"), "{calls}");
    // nothing else on origin moved
    assert_eq!(
        git(&w.origin, &["for-each-ref", "--format=%(refname)"]),
        "refs/heads/main\nrefs/heads/pr/x"
    );
}

/// Each check refuses with nothing sent: origin no longer at old, a new that is not a merge of
/// old, and a merge of old whose tree is not the one `cake stand --merge` makes.
#[test]
fn a_stand_order_that_fails_a_check_sends_nothing() {
    let w = world();
    let (old, new) = stood_pr_branch(&w);
    // a merge of old and main with one more file in it: the right parents, the wrong tree
    git(&w.work, &["checkout", "-q", "--detach", &old]);
    git(&w.work, &["merge", "-q", "--no-ff", "--no-commit", "main"]);
    std::fs::write(w.work.join("extra.txt"), "x\n").unwrap();
    git(&w.work, &["add", "extra.txt"]);
    git(&w.work, &["commit", "-qm", "not the stand"]);
    let forged = git(&w.work, &["rev-parse", "HEAD"]);
    git(&w.work, &["checkout", "-q", "wip"]);
    // a commit on old that is no merge
    let plain = git(&w.work, &["commit-tree", &format!("{old}^{{tree}}"), "-p", &old, "-m", "plain"]);
    // a merge of old and a commit that is not on origin's main: what it brings in is no trunk's
    git(&w.work, &["checkout", "-q", "-b", "side", "main"]);
    std::fs::write(w.work.join("s.txt"), "s\n").unwrap();
    git(&w.work, &["add", "s.txt"]);
    git(&w.work, &["commit", "-qm", "not on the trunk"]);
    git(&w.work, &["checkout", "-q", "--detach", &old]);
    git(&w.work, &["merge", "-q", "--no-ff", "-m", "merge side", "side"]);
    let off_trunk = git(&w.work, &["rev-parse", "HEAD"]);
    git(&w.work, &["checkout", "-q", "wip"]);
    let cases = [
        (forged.as_str(), "is not that stand"),
        (plain.as_str(), "1 parent(s)"),
        (off_trunk.as_str(), "is not in origin's main"),
    ];
    for (i, (to, says)) in cases.iter().enumerate() {
        let id = format!("m{i}");
        inbox(
            &w,
            &[serde_json::json!({"msg_id": id, "from": "bobby", "text": format!("cake stand o/r pr/x {old} {to}")})],
        );
        // this case's own reply, not one an earlier case left in the log
        let said = served_lines(&w);
        assert!(said.contains(says), "{says}: {said}");
        assert!(
            said.contains("chitin say --as cake-serve bobby o/r pr/x: nothing was sent:"),
            "{said}"
        );
        assert_eq!(git(&w.origin, &["rev-parse", "refs/heads/pr/x"]), old);
    }
    // origin moved past old: the order names an old origin no longer holds
    let theirs = git(&w.work, &["commit-tree", &format!("{old}^{{tree}}"), "-p", &old, "-m", "theirs"]);
    git(&w.work, &["push", "-q", "origin", &format!("{theirs}:refs/heads/pr/x")]);
    inbox(
        &w,
        &[serde_json::json!({"msg_id": "m9", "from": "bobby", "text": format!("cake stand o/r pr/x {old} {new}")})],
    );
    serve(&w);
    let calls = std::fs::read_to_string(&w.log).unwrap();
    assert!(calls.contains("not the signed old commit"), "{calls}");
    assert_eq!(git(&w.origin, &["rev-parse", "refs/heads/pr/x"]), theirs);
}

/// A stand order is refused, nothing sent, for a trunk however it is one: by name, as the target
/// plan's own trunk (here `next`, which is neither GitHub's default branch nor recorded by the
/// clone), and as GitHub's default branch; for a wip (not an order at all); when GitHub answers
/// the repository under another name; and for an origin whose URL names another repository.
#[test]
fn a_stand_order_for_a_trunk_a_wip_or_another_repository_sends_nothing() {
    let w = world();
    let plan = std::fs::read_to_string(w.work.join(PLAN)).unwrap();
    assert!(plan.starts_with("[meta]\nbase='main'\n"), "{plan}");
    std::fs::write(
        w.work.join(PLAN),
        plan.replacen("[meta]\nbase='main'\n", "[meta]\nbase='main'\ntrunk='next'\n", 1),
    )
    .unwrap();
    let (old, new) = ("1".repeat(40), "2".repeat(40));
    let gh = std::fs::read_to_string(&w.gh).unwrap();
    let answer = "\"default_branch\":\"main\",\"full_name\":\"o/r\"";
    assert!(gh.contains(answer), "{gh}");
    let github_answers = |default: &str, full: &str| {
        script(
            &w.gh,
            &gh.replace(
                answer,
                &format!("\"default_branch\":\"{default}\",\"full_name\":\"{full}\""),
            ),
        );
    };
    let origin_before = git(&w.origin, &["for-each-ref"]);
    let refused = |id: &str, branch: &str, says: &str| {
        inbox(
            &w,
            &[serde_json::json!({"msg_id": id, "from": "bobby", "text": format!("cake stand o/r {branch} {old} {new}")})],
        );
        let said = served_lines(&w);
        assert!(said.contains(says), "{branch}: {says}: {said}");
        assert!(said.contains("nothing was sent"), "{branch}: {said}");
        assert!(said.contains(&format!("chitin ack {id} done")), "{branch}: {said}");
        assert_eq!(
            git(&w.origin, &["for-each-ref"]),
            origin_before,
            "{branch}: nothing was sent"
        );
    };
    refused("t1", "main", "`main` is a trunk");
    // the plan's trunk: neither main, master, trunk, GitHub's default nor the clone's record
    refused("t2", "next", "`next` is a trunk");
    github_answers("dev", "o/r");
    refused("t3", "dev", "`dev` is a trunk");
    github_answers("main", "o/r");
    refused("t4", "wip/x", "not an order");
    github_answers("main", "o/renamed");
    refused("t5", "pr/x", "GitHub answers o/r with o/renamed");
    github_answers("main", "o/r");
    git(
        &w.work,
        &["remote", "set-url", "origin", "https://github.com/someone/else.git"],
    );
    refused("t6", "pr/x", "pushes to someone/else on GitHub, not to o/r");
}

/// `senders` does not apply to a stand order either way: a list that does not name bobby
/// neither drops his signed stand order nor stops it, and he gets the reply.
#[test]
fn bobbys_stand_order_is_carried_out_when_senders_does_not_list_him() {
    let w = world();
    let (old, new) = stood_pr_branch(&w);
    let t = std::fs::read_to_string(&w.targets).unwrap();
    std::fs::write(&w.targets, format!("senders = ['claude-break-glass']\n{t}")).unwrap();
    inbox(
        &w,
        &[serde_json::json!({"msg_id": "s1", "from": "bobby", "text": format!("cake stand o/r pr/x {old} {new}")})],
    );
    let said = served_lines(&w);
    assert!(
        said.contains(&format!(
            "chitin say --as cake-serve bobby o/r pr/x: pushed {old} -> {new} (a fast-forward)"
        )),
        "{said}"
    );
    assert!(said.contains("chitin ack s1 done"), "{said}");
    assert_eq!(git(&w.origin, &["rev-parse", "refs/heads/pr/x"]), new);
}

/// The world's wip made clax-shaped: a root Cargo workspace like empathic/clax's (members with a
/// comment among them), the root manifest and lock taken by pr/1 with one crate and the other crate
/// by pr/2. So pr/1's tree names a member it does not have, and baking it derives the slice's own
/// workspace (`cargo metadata --offline`, then `--locked`): a real bake, which needs cargo on PATH.
fn clax_wip(w: &World) {
    let p = &w.work;
    std::fs::write(
        p.join("Cargo.toml"),
        "[workspace]\nmembers = [\n    \"crates/clax-bot\",\n    # the fleet's crate, served on its own\n    \"crates/clax-fleet\",\n]\nresolver = \"2\"\n",
    )
    .unwrap();
    for c in ["clax-bot", "clax-fleet"] {
        std::fs::create_dir_all(p.join(format!("crates/{c}/src"))).unwrap();
        std::fs::write(
            p.join(format!("crates/{c}/Cargo.toml")),
            format!("[package]\nname = \"{c}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
        )
        .unwrap();
        std::fs::write(p.join(format!("crates/{c}/src/lib.rs")), "").unwrap();
    }
    let o = Command::new("cargo")
        .args(["generate-lockfile", "--offline"])
        .current_dir(p)
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    std::fs::write(
        p.join(PLAN),
        "[meta]\nbase='main'\n\
         [[slice]]\nid='pr/1'\ntake=['a.txt','Cargo.toml','Cargo.lock','crates/clax-bot/**']\n\
         [[slice]]\nid='pr/2'\ntake=['b.txt','crates/clax-fleet/**']\n\
         [fridge]\ntake=[]\nnever=['.qual','cake/live/**']\n",
    )
    .unwrap();
    git(p, &["add", "-A"]);
    // amended into the one wip commit: a wip is one commit on main, or it is not served
    git(p, &["commit", "-q", "--amend", "-m", "wip: the clax workspace"]);
}

/// The targets file's `wip` set to `to` (a commit or a branch).
fn target_wip(w: &World, to: &str) {
    let t = std::fs::read_to_string(&w.targets).unwrap();
    let old = target_field(w, "wip");
    std::fs::write(&w.targets, t.replace(&format!("wip = '{old}'"), &format!("wip = '{to}'"))).unwrap();
}

/// The commit a listing says a slice is pushed as (`... pushed as <commit>: ...`).
fn pushed_as(listing: &str, slice: &str) -> String {
    let l = listing
        .lines()
        .find(|l| l.starts_with(&format!("# o/r {slice}: branch ")))
        .unwrap_or_else(|| panic!("no push line for {slice}: {listing}"));
    l.split("pushed as ").nth(1).unwrap().split(':').next().unwrap().to_string()
}

#[test]
fn a_wip_branch_is_read_at_origins_head_and_the_signed_order_bakes_that_commit() {
    let w = world();
    clax_wip(&w);
    let listed = git(&w.work, &["rev-parse", "wip"]);
    git(&w.work, &["push", "-q", "origin", "wip:refs/heads/wip/bdelanghe"]);
    target_wip(&w, "wip/bdelanghe");
    // both forms name the commit origin's head was when they were listed, before `plan`
    let o = orders(&w, &["--slice", "pr/1"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let listing = String::from_utf8(o.stdout).unwrap();
    let line = listing.lines().last().unwrap().to_string();
    assert!(
        line.starts_with(&format!("cake serve o/r pr/1 wip {listed} plan ")),
        "{listing}"
    );
    let plan = plan_order_listing(&w);
    assert!(
        plan.lines()
            .last()
            .unwrap()
            .starts_with(&format!("cake serve o/r all 2 slices wip {listed} plan ")),
        "{plan}"
    );
    assert!(plan.contains(&format!("from wip {listed} (origin's head of wip/bdelanghe")), "{plan}");
    // the head is kept under refs/cake/wip, never as a branch of the clone
    assert_eq!(git(&w.work, &["rev-parse", "refs/cake/wip/wip/bdelanghe"]), listed);
    let commit = pushed_as(&listing, "pr/1");
    // the wip moves on origin after the listing: the signed order still bakes what it names
    git(&w.work, &["checkout", "-qb", "later"]);
    std::fs::write(w.work.join("a.txt"), "a\nA\nlater\n").unwrap();
    git(&w.work, &["commit", "-qam", "wip: later"]);
    git(&w.work, &["push", "-q", "origin", "later:refs/heads/wip/bdelanghe"]);
    git(&w.work, &["checkout", "-q", "wip"]);
    inbox(
        &w,
        &[serde_json::json!({"msg_id": "m1", "from": "bobby", "text": line})],
    );
    serve(&w);
    let calls = std::fs::read_to_string(&w.log).unwrap();
    assert!(
        calls.contains("chitin say --as cake-serve bobby pr/1: served https://github.com/o/r/pull/7"),
        "{calls}"
    );
    let commit = signed_copy_on_origin(&w, "cake/pr/1", &commit);
    // the clax slice's own workspace: the member it lacks is gone, its lock still loads
    let toml = git(&w.origin, &["show", &format!("{commit}:Cargo.toml")]);
    assert!(toml.contains("crates/clax-bot") && !toml.contains("\"crates/clax-fleet\""), "{toml}");
    assert!(git(&w.origin, &["show", &format!("{commit}:Cargo.lock")]).contains("name = \"clax-bot\""));
}

#[test]
fn an_order_without_the_wip_commit_of_a_wip_branch_or_naming_another_than_the_pin_sends_nothing() {
    let w = world();
    let pinned = target_field(&w, "wip");
    let sha = plan_sha(&w);
    let other = "c".repeat(40);
    // a pinned target: an order naming another commit than the pin
    inbox(
        &w,
        &[serde_json::json!({"msg_id": "m1", "from": "bobby", "text": format!("cake serve o/r pr/1 wip {other} plan {sha}")})],
    );
    serve(&w);
    let calls = std::fs::read_to_string(&w.log).unwrap();
    assert!(calls.contains(&format!("names wip {other}, and o/r is pinned to {pinned}")), "{calls}");
    // a branch target: an order naming no commit
    git(&w.work, &["push", "-q", "origin", "wip:refs/heads/wip/bdelanghe"]);
    target_wip(&w, "wip/bdelanghe");
    inbox(
        &w,
        &[serde_json::json!({"msg_id": "m2", "from": "bobby", "text": format!("cake serve o/r pr/1 plan {sha}")})],
    );
    serve(&w);
    let calls = std::fs::read_to_string(&w.log).unwrap();
    assert!(calls.contains("is the branch wip/bdelanghe, so its order names the commit"), "{calls}");
    assert!(!calls.contains("-X POST"), "{calls}");
    assert!(git(&w.origin, &["for-each-ref", "refs/heads/cake"]).is_empty());
    // signed-serve reads no head: nothing was fetched into the clone for it
    assert!(git(&w.work, &["for-each-ref", "refs/cake/wip"]).is_empty());
}

#[test]
fn plan_order_out_writes_each_targets_order_for_readers_that_read_no_network() {
    let w = world();
    let printed = plan_order_listing(&w);
    let dir = w.state.parent().unwrap().join("plan-orders");
    let o = orders(&w, &["--plan-order", "--out", dir.to_str().unwrap(), "--now", "1765600000"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("o-r.json")).unwrap()).unwrap();
    assert_eq!(v["repo"], "o/r");
    assert_eq!(v["at"], 1765600000);
    assert_eq!(v["all"], true);
    // the same order line `--plan-order` prints, and the same `#` lines of what signing it causes
    assert_eq!(v["order"].as_str().unwrap(), printed.lines().last().unwrap());
    let comments: Vec<&str> = printed.lines().filter(|l| l.starts_with('#')).collect();
    assert_eq!(v["comments"].as_array().unwrap().len(), comments.len(), "{v}");
    assert!(!dir.join("o-r.json.tmp").exists());
    for extra in [vec!["--out", dir.to_str().unwrap()], vec!["--plan-order", "--queue", "--out", dir.to_str().unwrap()]] {
        let o = orders(&w, &extra);
        assert!(!o.status.success(), "{extra:?} was accepted");
    }
}

/// origin's wip/bob: main + two commits. Returns (that commit, the flattened one: one commit on
/// main with its tree, unsigned).
fn two_commit_wip_and_its_flatten(w: &World) -> (String, String) {
    // detached: the work repo's own `wip` branch leaves no room for a local `wip/bob`
    git(&w.work, &["checkout", "-q", "--detach", "wip"]);
    std::fs::write(w.work.join("c.txt"), "c\n").unwrap();
    git(&w.work, &["add", "c.txt"]);
    git(&w.work, &["commit", "-qm", "wip: c"]);
    git(&w.work, &["push", "-q", "origin", "HEAD:refs/heads/wip/bob"]);
    let lease = git(&w.work, &["rev-parse", "HEAD"]);
    let tip = git(
        &w.work,
        &["commit-tree", &format!("{lease}^{{tree}}"), "-p", "main", "-m", "wip: bob"],
    );
    git(&w.work, &["checkout", "-q", "wip"]);
    (lease, tip)
}

/// A fakehub on loopback for a stand-push, holding what GitHub holds of o/r: main, and wip/bob at
/// `lease`. Its runtime lives as long as the returned handle.
struct Hub {
    url: String,
    fake: std::sync::Arc<std::sync::Mutex<cake_gh::Fake>>,
    _rt: tokio::runtime::Runtime,
}

fn hub(w: &World, lease: &str) -> Hub {
    let mut f = cake_gh::Fake::default();
    let main = git(&w.work, &["rev-parse", "main"]);
    let tree = |c: &str| git(&w.work, &["rev-parse", &format!("{c}^{{tree}}")]);
    f.put_commit("o/r", &main, &tree(&main), &[]);
    let below = git(&w.work, &["rev-parse", &format!("{lease}^")]);
    f.put_commit("o/r", &below, &tree(&below), &[main.as_str()]);
    f.put_commit("o/r", lease, &tree(lease), &[below.as_str()]);
    f.set_ref("o/r", "refs/heads/main", &main);
    f.set_ref("o/r", "refs/heads/wip/bob", lease);
    let fake = std::sync::Arc::new(std::sync::Mutex::new(f));
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
    let l = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    rt.spawn(cake_gh::fakehub::serve(l, fake.clone()));
    Hub { url, fake, _rt: rt }
}

impl Hub {
    fn wip(&self) -> Option<String> {
        self.fake.lock().unwrap().ref_of("o/r", "refs/heads/wip/bob")
    }
    fn pin(&self, lease: &str) -> Option<String> {
        self.fake.lock().unwrap().ref_of("o/r", &format!("refs/cake/pins/{lease}"))
    }
}

/// One `cake signed-serve` pass with `--hub` (none: `None`), and a stand-in `git` first on PATH that
/// logs each call (`git ...` lines in `w.log`) and runs the real one. What the pass added to the
/// log.
fn serve_through(w: &World, hub: Option<&str>) -> String {
    let root = w.state.parent().unwrap();
    let bin = root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let real = String::from_utf8(Command::new("sh").args(["-c", "command -v git"]).output().unwrap().stdout).unwrap();
    script(
        &bin.join("git"),
        &format!("#!/bin/sh\necho \"git $*\" >> '{}'\nexec '{}' \"$@\"\n", w.log.display(), real.trim()),
    );
    pin_the_plan(w);
    let seen = std::fs::read_to_string(&w.log).map(|s| s.len()).unwrap_or(0);
    let mut a = vec!["signed-serve", "--targets", w.targets.to_str().unwrap(), "--state", w.state.to_str().unwrap()];
    if let Some(h) = hub {
        a.extend(["--hub", h]);
    }
    let o = Command::new(env!("CARGO_BIN_EXE_cake"))
        .current_dir(&w.work)
        .env("XDG_STATE_HOME", concat!(env!("CARGO_TARGET_TMPDIR"), "/xdg-state"))
        .env("PATH", format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()))
        .env("CAKE_GH", &w.gh)
        .env("CAKE_CHITIN", &w.chitin)
        .env_remove("CAKE_HUB_KEY_FILE")
        .env_remove("CAKE_HUB_KEY")
        .args(&a)
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    std::fs::read_to_string(&w.log).unwrap()[seen..].to_string()
}

fn lines_of<'a>(log: &'a str, word: &str) -> std::collections::BTreeSet<&'a str> {
    log.lines().filter(|l| l.starts_with(word)).collect()
}

/// `cake stand-push <repo> <wip> <lease> <tip>` from bobby: GitHub's wip/bob moves to the one
/// flattened commit over its API, through the hub, the lease kept on refs/cake/pins/<lease>. No
/// gh runs, and no git runs for it: the pass runs the git calls a pass with no order runs, and no
/// other. The same order from any other sender sends nothing.
#[test]
fn bobbys_stand_push_order_moves_the_wip_over_the_api_with_no_git_or_gh() {
    let w = world();
    let (lease, tip) = two_commit_wip_and_its_flatten(&w);
    let h = hub(&w, &lease);
    let order = format!("cake stand-push o/r wip/bob {lease} {tip}");
    inbox(&w, &[serde_json::json!({"msg_id": "m1", "from": "claude-break-glass", "text": order})]);
    let refused = serve_through(&w, Some(&h.url));
    assert!(refused.contains("only bobby's own signature"), "{refused}");
    assert_eq!(h.wip().as_deref(), Some(lease.as_str()), "nothing was sent");

    inbox(&w, &[serde_json::json!({"msg_id": "m2", "from": "bobby", "text": order})]);
    let out = serve_through(&w, Some(&h.url));
    assert_eq!(h.wip().as_deref(), Some(tip.as_str()), "{out}");
    assert_eq!(h.pin(&lease).as_deref(), Some(lease.as_str()), "{out}");
    assert!(out.contains(&format!("o/r wip/bob: pushed {lease} -> {tip} over GitHub's API")), "{out}");
    assert!(out.contains("chitin ack m2 done"), "{out}");
    // no gh at all, and only the git calls of a pass with no order (the plan read)
    assert!(lines_of(&out, "gh ").is_empty(), "{out}");
    assert!(lines_of(&out, "git ").is_subset(&lines_of(&refused, "git ")), "{out}\n---\n{refused}");
    assert!(!out.contains("git push"), "{out}");
    // git's origin was not pushed to: the push was GitHub's API
    assert_eq!(git(&w.origin, &["rev-parse", "refs/heads/wip/bob"]), lease);
}

/// Each check refuses with nothing sent: a tip whose tree is not the lease's, a tip whose parent is
/// not main, a tip of two commits, a signed tip, a lease GitHub no longer holds, a tip the serving
/// clone does not have, and a signed-serve started without --hub.
#[test]
fn a_stand_push_order_that_fails_a_check_sends_nothing() {
    let w = world();
    let (lease, tip) = two_commit_wip_and_its_flatten(&w);
    let h = hub(&w, &lease);
    let main = git(&w.work, &["rev-parse", "main"]);
    let other_tree = git(&w.work, &["rev-parse", "main^{tree}"]);
    let changed = git(&w.work, &["commit-tree", &other_tree, "-p", &main, "-m", "wip: other"]);
    let off_main = git(&w.work, &["commit-tree", &format!("{lease}^{{tree}}"), "-p", &format!("{lease}^"), "-m", "wip: off"]);
    let one = git(&w.work, &["commit-tree", &format!("{lease}^{{tree}}"), "-p", &main, "-m", "wip: one"]);
    let two = git(&w.work, &["commit-tree", &format!("{lease}^{{tree}}"), "-p", &one, "-m", "wip: two"]);
    let signed_text = format!(
        "tree {}\nparent {main}\nauthor t <t@t> 1765000000 +0000\ncommitter t <t@t> 1765000000 +0000\ngpgsig -----BEGIN SSH SIGNATURE-----\n U1NIU0lH\n -----END SSH SIGNATURE-----\n\nwip: signed\n",
        git(&w.work, &["rev-parse", &format!("{lease}^{{tree}}")])
    );
    let f = w.state.parent().unwrap().join("signed-commit");
    std::fs::write(&f, signed_text).unwrap();
    let signed = git(&w.work, &["hash-object", "-t", "commit", "-w", f.to_str().unwrap()]);
    let absent = "0123456789abcdef0123456789abcdef01234567".to_string();
    let moved = format!("origin's wip/bob is {lease}, not the lease {main}");
    let cases = [
        (lease.as_str(), changed.as_str(), "it changes no file", true),
        (lease.as_str(), off_main.as_str(), "is not one commit on main", true),
        (lease.as_str(), two.as_str(), "is not one commit on main", true),
        (lease.as_str(), signed.as_str(), "is signed (a gpgsig header)", true),
        (main.as_str(), one.as_str(), moved.as_str(), true),
        (lease.as_str(), absent.as_str(), "make the stand in this clone first", true),
        (lease.as_str(), tip.as_str(), "started without --hub", false),
    ];
    for (k, (lease_of, tip, why, with_hub)) in cases.iter().enumerate() {
        let id = format!("m{k}");
        inbox(&w, &[serde_json::json!({"msg_id": id, "from": "bobby", "text": format!("cake stand-push o/r wip/bob {lease_of} {tip}")})]);
        let out = serve_through(&w, with_hub.then_some(h.url.as_str()));
        assert!(out.contains("nothing was sent") && out.contains(why), "{why}: {out}");
        assert!(lines_of(&out, "gh ").is_empty(), "{out}");
        assert_eq!(h.wip().as_deref(), Some(lease.as_str()), "{why}");
        assert_eq!(h.pin(&lease), None, "{why}: the lease is kept only once every check holds");
    }
}

/// `cake signed-orders --stand-push` prints the order line signed-serve reads, after `#` lines;
/// a branch that is not a wip, or a short id, gets no line.
#[test]
fn signed_orders_stand_push_prints_the_one_order_line() {
    let w = world();
    let (lease, tip) = two_commit_wip_and_its_flatten(&w);
    let o = cake(&w, &["signed-orders", "--stand-push", "--repo", "o/r", "--wip", "wip/bob", "--lease", &lease, "--tip", &tip]);
    let out = String::from_utf8_lossy(&o.stdout).to_string();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let lines: Vec<&str> = out.lines().filter(|l| !l.starts_with('#')).collect();
    assert_eq!(lines, [format!("cake stand-push o/r wip/bob {lease} {tip}")]);
    for bad in [["pr/x", lease.as_str(), tip.as_str()], ["wip/bob", &lease[..12], tip.as_str()]] {
        let o = cake(&w, &["signed-orders", "--stand-push", "--repo", "o/r", "--wip", bad[0], "--lease", bad[1], "--tip", bad[2]]);
        assert!(!o.status.success());
        assert!(!String::from_utf8_lossy(&o.stdout).contains("cake stand-push"));
    }
}

/// origin's wip/bob (main + two commits), then main moves on origin by one commit that gives `file`
/// the content `text`. Returns (origin's wip/bob, origin's main); nothing is stood yet.
fn wip_behind_main(w: &World, file: &str, text: &str) -> (String, String) {
    let (old, _) = two_commit_wip_and_its_flatten(w);
    git(&w.work, &["checkout", "-q", "main"]);
    std::fs::write(w.work.join(file), text).unwrap();
    git(&w.work, &["add", file]);
    git(&w.work, &["commit", "-qm", "main: moves"]);
    git(&w.work, &["push", "-q", "origin", "main"]);
    git(&w.work, &["checkout", "-q", "wip"]);
    (old, git(&w.work, &["rev-parse", "main"]))
}

/// `from` with main merged into it, made on no branch.
fn main_merged_into(w: &World, from: &str) -> String {
    git(&w.work, &["checkout", "-q", "--detach", from]);
    git(&w.work, &["merge", "-q", "--no-ff", "-m", "Merge main", "main"]);
    let tip = git(&w.work, &["rev-parse", "HEAD"]);
    git(&w.work, &["checkout", "-q", "wip"]);
    tip
}

fn list_stand_merge(w: &World, old: &str, tip: &str) -> std::process::Output {
    let t = w.targets.to_str().unwrap();
    cake(w, &["signed-orders", "--stand-push", "--merge", "--targets", t, "--repo", "o/r", "--wip", "wip/bob", "--lease", old, "--tip", tip])
}

/// What `signed-orders --stand-push --merge` prints: its `#` lines, and the one order line.
fn stand_merge_order(w: &World, old: &str, tip: &str) -> (String, String) {
    let o = list_stand_merge(w, old, tip);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let out = String::from_utf8_lossy(&o.stdout).to_string();
    let (said, order): (Vec<&str>, Vec<&str>) = out.lines().partition(|l| l.starts_with('#'));
    assert_eq!(order.len(), 1, "{out}");
    (said.join("\n"), order[0].to_string())
}

fn order_from(w: &World, id: &str, from: &str, order: &str) -> String {
    inbox(w, &[serde_json::json!({"msg_id": id, "from": from, "text": order})]);
    let said = served_lines(w);
    assert!(said.contains(&format!("chitin ack {id} done")), "{said}");
    said
}

fn origins_wip(w: &World) -> String {
    git(&w.origin, &["rev-parse", "refs/heads/wip/bob"])
}

/// The merge form of a stand-push: main was merged into the wip, so its content changed, and the
/// line says what. From bobby it is one fast-forward of origin's wip; from anyone else nothing is
/// sent; a second time, the answer is that origin already holds the tip.
#[test]
fn bobbys_stand_push_order_fast_forwards_a_wip_main_was_merged_into() {
    let w = world();
    let (old, main) = wip_behind_main(&w, "d.txt", "d\n");
    let tip = main_merged_into(&w, &old);
    let (said, order) = stand_merge_order(&w, &old, &tip);
    // the wip: a.txt, b.txt, .qual, the plan and c.txt; main's own d.txt is no change of the wip's
    assert_eq!(
        order,
        format!(
            "cake stand-push o/r wip/bob {old} {tip} merges main {main} was 5 files +16 -0 now 5 files +16 -0 undone 0 beyond merge 0 commits 1"
        )
    );
    assert!(said.contains("a fast-forward"), "{said}");
    assert_eq!(origins_wip(&w), old, "listing sends nothing");

    let out = order_from(&w, "m1", "claude-break-glass", &order);
    assert!(out.contains("only bobby's own signature"), "{out}");
    assert_eq!(origins_wip(&w), old, "nothing was sent");

    let out = order_from(&w, "m2", "bobby", &order);
    assert_eq!(origins_wip(&w), tip, "{out}");
    assert!(
        out.contains(&format!("o/r wip/bob: pushed {old} -> {tip} (a fast-forward that merges main {main})")),
        "{out}"
    );
    assert_eq!(
        git(&w.origin, &["for-each-ref", "--format=%(refname) %(objectname)"]),
        format!("refs/heads/main {main}\nrefs/heads/wip/bob {tip}"),
        "nothing else moved"
    );

    let out = order_from(&w, "m3", "bobby", &order);
    assert!(out.contains(&format!("o/r wip/bob: already there: origin holds {tip}")), "{out}");
    assert!(!out.contains("moved") && !out.contains("nothing was sent"), "{out}");
    assert_eq!(origins_wip(&w), tip);
}

/// A push git reports as failed is answered by what origin holds afterwards: the tip (the answer
/// was lost), the old head, another commit, or nothing that can be read. A pre-push hook in the
/// serving clone stands in for each.
#[test]
fn a_merge_form_push_that_fails_is_answered_by_what_origin_holds_then() {
    let w = world();
    let (old, _) = wip_behind_main(&w, "d.txt", "d\n");
    let tip = main_merged_into(&w, &old);
    let (_, order) = stand_merge_order(&w, &old, &tip);
    let theirs = git(&w.work, &["commit-tree", &format!("{old}^{{tree}}"), "-p", &old, "-m", "wip: later"]);
    git(&w.work, &["push", "-q", "origin", &format!("{theirs}:refs/heads/other")]);
    let hook = w.work.join(".git/hooks/pre-push");
    let origin = w.origin.display().to_string();
    let back = || git(&w.origin, &["update-ref", "refs/heads/wip/bob", &old]);

    script(&hook, "#!/bin/sh\nexit 1\n");
    let out = order_from(&w, "m1", "bobby", &order);
    assert!(out.contains(&format!("nothing was sent: origin still holds the old head {old}")), "{out}");
    assert_eq!(origins_wip(&w), old);

    script(
        &hook,
        &format!("#!/bin/sh\ngit push -q --no-verify '{origin}' {tip}:refs/heads/wip/bob\nexit 1\n"),
    );
    let out = order_from(&w, "m2", "bobby", &order);
    assert!(out.contains(&format!("already there: origin holds {tip}, though git reported an error")), "{out}");
    assert!(!out.contains("nothing was sent"), "{out}");
    assert_eq!(origins_wip(&w), tip);
    back();

    script(
        &hook,
        &format!("#!/bin/sh\ngit --git-dir='{origin}' update-ref refs/heads/wip/bob {theirs}\nexit 0\n"),
    );
    let out = order_from(&w, "m3", "bobby", &order);
    assert!(out.contains("it is unknown whether") && out.contains(&format!("origin now holds {theirs}")), "{out}");
    assert!(!out.contains("nothing was sent"), "{out}");
    assert_eq!(origins_wip(&w), theirs, "the commit pushed in the race stays");
    back();

    script(&hook, &format!("#!/bin/sh\nmv '{origin}' '{origin}.away'\nexit 1\n"));
    let out = order_from(&w, "m4", "bobby", &order);
    assert!(out.contains("it is unknown whether") && out.contains("origin could not be read again"), "{out}");
    assert!(!out.contains("nothing was sent"), "{out}");
}

/// An order the signing prompt would not show whole is neither printed nor carried out, and one
/// padded with white space is no order.
#[test]
fn a_merge_form_order_the_prompt_would_not_show_whole_is_refused() {
    let w = world();
    let (old, _) = wip_behind_main(&w, "d.txt", "d\n");
    let tip = main_merged_into(&w, &old);
    let (_, order) = stand_merge_order(&w, &old, &tip);
    let long = format!("wip/{}", "b".repeat(80));
    git(&w.work, &["push", "-q", "origin", &format!("{old}:refs/heads/{long}")]);
    let why = "characters and the Touch ID prompt shows at most 300 whole";

    let t = w.targets.to_str().unwrap();
    let o = cake(
        &w,
        &["signed-orders", "--stand-push", "--merge", "--targets", t, "--repo", "o/r", "--wip", &long, "--lease", &old, "--tip", &tip],
    );
    let err = String::from_utf8_lossy(&o.stderr).to_string();
    assert!(!o.status.success() && err.contains(why), "{err}");
    assert!(!String::from_utf8_lossy(&o.stdout).contains("cake stand-push"));

    let out = order_from(&w, "m1", "bobby", &order.replace("wip/bob", &long));
    assert!(out.contains("nothing was sent") && out.contains(why), "{out}");
    assert_eq!(git(&w.origin, &["rev-parse", &format!("refs/heads/{long}")]), old);

    for (id, gap) in [("m2", "  was "), ("m3", "\nwas "), ("m4", "\twas ")] {
        let out = order_from(&w, id, "bobby", &order.replace(" was ", gap));
        assert!(out.contains("not an order"), "{gap:?}: {out}");
    }
    assert_eq!(origins_wip(&w), old);
}

/// Each tip a check refuses gets no order line, and an order that names it all the same sends
/// nothing, for the same reason.
#[test]
fn a_merge_stood_wip_that_fails_a_check_gets_no_order_and_is_not_pushed() {
    let w = world();
    let (old, main) = wip_behind_main(&w, "d.txt", "d\n");
    let tip = main_merged_into(&w, &old);
    let (_, order) = stand_merge_order(&w, &old, &tip);
    let tree = format!("{tip}^{{tree}}");
    let made = |args: &[&str]| {
        let mut a = vec!["commit-tree"];
        a.extend(args);
        git(&w.work, &a)
    };

    // main merged into the wip's first commit: the second is lost
    let lost = main_merged_into(&w, &format!("{old}^"));
    let no_main = made(&[&tree, "-p", &old, "-m", "no main"]);
    let on_top = made(&[&tree, "-p", &tip, "-m", "on top"]);
    let backwards = made(&[&tree, "-p", &main, "-p", &old, "-m", "wip merged into main"]);
    // someone else's commit on the wip, under the merge
    git(&w.work, &["checkout", "-q", "--detach", &old]);
    std::fs::write(w.work.join("e.txt"), "e\n").unwrap();
    git(&w.work, &["add", "e.txt"]);
    git(&w.work, &["-c", "user.email=else@t", "commit", "-qm", "someone else's"]);
    let theirs = git(&w.work, &["rev-parse", "HEAD"]);
    let others = main_merged_into(&w, &theirs);
    // the same merge with a signature in its header
    let raw = git(&w.work, &["cat-file", "commit", &tip]);
    let f = w.state.parent().unwrap().join("signed-merge");
    std::fs::write(
        &f,
        format!(
            "{}\n",
            raw.replacen(
                "\n\n",
                "\ngpgsig -----BEGIN SSH SIGNATURE-----\n U1NIU0lH\n -----END SSH SIGNATURE-----\n\n",
                1
            )
        ),
    )
    .unwrap();
    let signed = git(&w.work, &["hash-object", "-t", "commit", "-w", f.to_str().unwrap()]);
    let absent = "0123456789abcdef0123456789abcdef01234567".to_string();

    let refused = |id: &str, bad: &str, why: &str| {
        let o = list_stand_merge(&w, &old, bad);
        let err = String::from_utf8_lossy(&o.stderr).to_string();
        assert!(!o.status.success() && err.contains(why), "{why}: {err}");
        assert!(!String::from_utf8_lossy(&o.stdout).contains("cake stand-push"), "{why}");
        let out = order_from(&w, id, "bobby", &order.replace(&tip, bad));
        assert!(out.contains("nothing was sent") && out.contains(why), "{why}: {out}");
        assert_eq!(origins_wip(&w), old, "{why}");
    };
    refused("m1", &lost, "does not descend from the old head");
    refused("m2", &no_main, "the head origin has for main now");
    refused("m3", &on_top, "has 1 parent(s)");
    refused("m4", &backwards, "is not a merge of main's head");
    refused("m5", &others, "is by <else@t>, who has no commit on the wip");
    refused("m6", &signed, "is signed (a gpgsig header)");
    refused("m7", &absent, "is not a commit in");

    // a clone whose history is edited locally answers for no order at all
    git(&w.work, &["replace", &no_main, &on_top]);
    refused("m8", &tip, "has replace refs");
}

/// What the signed text says is checked again at the push: another number, a text cut short, main
/// moved since, and the wip moved since each send nothing.
#[test]
fn a_merge_form_order_that_no_longer_says_what_is_there_sends_nothing() {
    let w = world();
    let (old, main) = wip_behind_main(&w, "d.txt", "d\n");
    let tip = main_merged_into(&w, &old);
    let (_, order) = stand_merge_order(&w, &old, &tip);

    let out = order_from(&w, "m1", "bobby", &order.replace("beyond merge 0", "beyond merge 1"));
    assert!(out.contains("nothing was sent: the signed order says"), "{out}");
    let out = order_from(&w, "m2", "bobby", order.strip_suffix(" commits 1").unwrap());
    assert!(out.contains("not an order"), "{out}");
    // the first form does not take this tip either: it is not one commit with the old content
    let out = order_from(&w, "m3", "bobby", &format!("cake stand-push o/r wip/bob {old} {tip}"));
    assert!(out.contains("nothing was sent"), "{out}");
    assert_eq!(origins_wip(&w), old);

    let next = git(&w.work, &["commit-tree", &format!("{main}^{{tree}}"), "-p", &main, "-m", "main: again"]);
    git(&w.work, &["push", "-q", "origin", &format!("{next}:refs/heads/main")]);
    let out = order_from(&w, "m4", "bobby", &order);
    assert!(out.contains(&format!("does not contain {next}, the head origin has for main now")), "{out}");
    assert_eq!(origins_wip(&w), old);

    git(&w.work, &["push", "-q", "--force", "origin", &format!("{main}:refs/heads/main")]);
    let theirs = git(&w.work, &["commit-tree", &format!("{old}^{{tree}}"), "-p", &old, "-m", "wip: later"]);
    git(&w.work, &["push", "-q", "origin", &format!("{theirs}:refs/heads/wip/bob")]);
    let out = order_from(&w, "m5", "bobby", &order);
    assert!(out.contains(&format!("origin holds {theirs} for wip/bob, not the old head {old}")), "{out}");
    assert_eq!(origins_wip(&w), theirs, "the later commit stays");
}

/// A tip may hold what git's merge would not: a solved conflict is one file, and a merge that takes
/// main's side of everything shows as a change of nothing. Both are named before the line is signed.
#[test]
fn a_merge_form_order_shows_solved_conflicts_and_undone_work() {
    let w = world();
    let (old, main) = wip_behind_main(&w, "a.txt", "a\nM\n");
    // main and the wip both add a second line to a.txt; someone keeps both
    git(&w.work, &["checkout", "-q", "--detach", &old]);
    std::fs::write(w.work.join("a.txt"), "a\nA\nM\n").unwrap();
    git(&w.work, &["commit", "-qam", "both"]);
    let both = git(&w.work, &["rev-parse", "HEAD^{tree}"]);
    git(&w.work, &["checkout", "-q", "wip"]);
    let merge = |tree: &str| git(&w.work, &["commit-tree", tree, "-p", &old, "-p", &main, "-m", "Merge main"]);

    let undone = merge(&format!("{main}^{{tree}}"));
    let (said, order) = stand_merge_order(&w, &old, &undone);
    assert!(
        order.ends_with("was 5 files +16 -0 now 0 files +0 -0 undone 5 beyond merge 5 commits 1"),
        "{order}"
    );
    for f in ["a.txt", "b.txt", "c.txt", ".qual", PLAN] {
        assert!(said.lines().any(|l| l == format!("#   {f} (undone)")), "{f}: {said}");
    }

    // one file's work thrown away and as many lines written elsewhere: the sizes are the same
    git(&w.work, &["checkout", "-q", "--detach", &old]);
    std::fs::write(w.work.join("a.txt"), "a\nA\nM\n").unwrap();
    std::fs::write(w.work.join("e.txt"), "e\n").unwrap();
    git(&w.work, &["rm", "-q", "b.txt"]);
    git(&w.work, &["add", "-A"]);
    git(&w.work, &["commit", "-qm", "b.txt for e.txt"]);
    let swapped = git(&w.work, &["rev-parse", "HEAD^{tree}"]);
    git(&w.work, &["checkout", "-q", "wip"]);
    let (said, order) = stand_merge_order(&w, &old, &merge(&swapped));
    assert!(
        order.ends_with("was 5 files +16 -0 now 5 files +16 -0 undone 1 beyond merge 3 commits 1"),
        "{order}"
    );
    assert!(said.lines().any(|l| l == "#   b.txt (undone)"), "{said}");
    assert!(said.lines().any(|l| l == "#   e.txt"), "{said}");

    let solved = merge(&both);
    let (said, order) = stand_merge_order(&w, &old, &solved);
    assert!(
        order.ends_with("was 5 files +16 -0 now 5 files +16 -0 undone 0 beyond merge 1 commits 1"),
        "{order}"
    );
    assert!(said.lines().any(|l| l == "#   a.txt") && !said.contains("b.txt"), "{said}");
    let out = order_from(&w, "m1", "bobby", &order);
    assert_eq!(origins_wip(&w), solved, "{out}");
}

/// A target whose wip is the branch itself: `signed-orders --wip <commit>` lists the plan order at a
/// cut origin's head is not, and Bobby's one signature pushes that commit to the branch (leased,
/// origin's old commit kept) and then serves every slice.
#[test]
fn a_branch_wips_plan_order_at_an_unpushed_cut_pushes_it_then_serves() {
    let w = world();
    let wip = target_field(&w, "wip");
    git(&w.work, &["push", "-q", "origin", "main:refs/heads/wip/bdelanghe"]);
    let was = git(&w.work, &["rev-parse", "main"]);
    target_wip(&w, "wip/bdelanghe");
    let o = orders(&w, &["--repo", "o/r", "--wip", &wip, "--plan-order"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let out = String::from_utf8(o.stdout).unwrap();
    assert!(
        out.contains(&format!(
            "the wip wip/bdelanghe at {:?}: origin has {was}, pushed as {wip}: force-pushed first",
            w.origin.display().to_string()
        )),
        "{out}"
    );
    let line = out.lines().last().unwrap().to_string();
    assert!(
        line.starts_with(&format!("cake serve o/r all 2 slices wip {wip} plan ")),
        "{out}"
    );
    inbox(
        &w,
        &[serde_json::json!({"msg_id": "m1", "from": "bobby", "text": line})],
    );
    serve(&w);
    let calls = std::fs::read_to_string(&w.log).unwrap();
    assert_eq!(
        git(&w.origin, &["rev-parse", "refs/heads/wip/bdelanghe"]),
        wip,
        "{calls}"
    );
    let backup = format!("refs/heads/backup/wip-origin-{}", &was[..12]);
    assert_eq!(git(&w.work, &["rev-parse", &backup]), was, "{calls}");
    assert!(calls.contains("bobby o/r: all 2 slices served"), "{calls}");
    // a pinned target takes no --wip
    target_wip(&w, &wip);
    let o = orders(&w, &["--repo", "o/r", "--wip", &wip, "--plan-order"]);
    assert!(!o.status.success());
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("--wip is for a target whose wip is a branch"),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
}
