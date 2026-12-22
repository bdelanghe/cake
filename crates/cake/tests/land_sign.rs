//! `cake land` on `empathic/*` asks for Bobby's signature itself, end to end and offline: a
//! stand-in gh that holds one open, pinned, green PR and merges whatever it is asked to, logging
//! every call. No test reaches a real signer: the signing environment is replaced.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

const HEAD: &str = "74690c01725c883ac694a767833d33aa53f230d4";

struct World {
    _d: tempfile::TempDir,
    dir: PathBuf,
    gh: PathBuf,
    log: PathBuf,
}

fn golden(name: &str) -> serde_json::Value {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../cake-gh/tests/golden/github/cake")
        .join(name);
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}

/// A plan of one pinned slice (`cake/one`), and a gh whose GitHub has its PR #2 open on main with
/// a green head. A merge-async is accepted and reported merged.
fn world() -> World {
    world_at("empathic/toolpath")
}

/// The same, with GitHub naming the pull request's repository `full_name`.
fn world_at(full_name: &str) -> World {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path().to_path_buf();
    std::fs::write(
        dir.join("plan.toml"),
        "[meta]\nbase='main'\n[[slice]]\nid='one'\ntake=['a.txt']\n[fridge]\ntake=[]\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("cake.pins"),
        "[[pin]]\nslice = 'one'\ntree = 't'\nbody_sha256 = 'b'\n",
    )
    .unwrap();
    // recorded replies (cake-gh's goldens), with this PR's branch and head in place
    let mut pr = golden("pulls-create-2.json");
    pr["head"]["ref"] = "cake/one".into();
    pr["head"]["sha"] = HEAD.into();
    pr["base"]["ref"] = "main".into();
    pr["base"]["repo"]["full_name"] = full_name.into();
    pr["state"] = "open".into();
    std::fs::write(dir.join("pulls.json"), format!("[{pr}]")).unwrap();
    std::fs::write(dir.join("pr.json"), pr.to_string()).unwrap();
    std::fs::write(
        dir.join("checks.json"),
        golden("check-runs-74690c0.json").to_string(),
    )
    .unwrap();
    let (gh, log) = (dir.join("gh"), dir.join("gh.log"));
    std::fs::write(
        &gh,
        format!(
            "#!/bin/sh\necho \"$*\" >> '{log}'\ncat > '{d}/body'\nok() {{ printf 'HTTP/2.0 200 OK\\n\\n'; }}\ncase \"$*\" in\n\
             *'-X PUT'*merge-async*) cp '{d}/body' '{d}/merge-body.json'; [ -f '{d}/after-merge.json' ] && cp '{d}/after-merge.json' '{d}/pr.json'; [ -f '{d}/read-fails-after-merge' ] && touch '{d}/read-fails'; printf 'HTTP/2.0 202 Accepted\\n\\n{{\"status\":\"pending\",\"details\":{{\"uuid\":\"u1\"}}}}' ;;\n\
             *merge-async/u1*) ok; if [ -f '{d}/stays-pending' ]; then printf '{{\"status\":\"pending\"}}'; else printf '{{\"status\":\"merged\",\"details\":{{\"message\":\"merged\"}}}}'; fi ;;\n\
             *check-runs*) ok; cat '{d}/checks.json' ;;\n\
             *contents/cake/pr-text.toml*) if [ -f '{d}/asks' ]; then cat '{d}/asks'; else printf 'HTTP/2.0 404 Not Found\\n\\n{{\"message\":\"Not Found\"}}'; fi ;;\n\
             *rules/branches/*) ok; printf '[]' ;;\n\
             *stacks*) ok; printf '[]' ;;\n\
             *'pulls?head='*) ok; cat '{d}/pulls.json' ;;\n\
             *pulls/2*) if [ -f '{d}/read-fails' ]; then printf 'HTTP/2.0 500 Internal Server Error\\n\\n{{\"message\":\"Server Error\"}}'; else ok; cat '{d}/pr.json'; fi ;;\n\
             *) printf 'HTTP/2.0 404 Not Found\\n\\n{{\"message\":\"Not Found\"}}' ;;\n\
             esac\n",
            log = log.display(),
            d = dir.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    // Running a script this thread just wrote fails with ETXTBSY while another test's fork still
    // holds a copy of the write descriptor (it has not exec'd yet): wait that out, as accept.rs does
    for _ in 0..200 {
        match Command::new(&gh).output() {
            Err(e) if e.raw_os_error() == Some(26) => {
                std::thread::sleep(std::time::Duration::from_millis(10))
            }
            _ => break,
        }
    }
    let _ = std::fs::remove_file(&log);
    World {
        _d: d,
        dir,
        gh,
        log,
    }
}

fn land(w: &World, repo: &str) -> std::process::Output {
    land_signing(w, repo, &[])
}

/// `land` with the signing environment given. Nothing of this machine's own signing setup leaks
/// in: no seat file, no signer (so a test never raises a real Touch ID prompt), no sign page.
fn land_signing(w: &World, repo: &str, env: &[(&str, &str)]) -> std::process::Output {
    land_signing_with(w, repo, env, &[])
}

/// [`land_signing`], with more arguments after the rest (`--sign passkey`).
fn land_signing_with(w: &World, repo: &str, env: &[(&str, &str)], more: &[&str]) -> std::process::Output {
    let mut c = Command::new(env!("CARGO_BIN_EXE_cake"));
    c.current_dir(&w.dir)
        // never the host's state folder: a landing asks for fresh shop snapshots there
        .env("XDG_STATE_HOME", w.dir.join("xdg-state"))
        .env("CAKE_GH", &w.gh)
        .env("CAKE_SIGN_SEAT", w.dir.join("no-seat.json"))
        .env("CAKE_SIGN_CREDENTIALS", w.dir.join("creds.json"))
        .env("CAKE_SIGN_GRANT", w.dir.join("grant.json"))
        // read only by a test-signers build: the tests' grants are dated by the clock, and a
        // floor of 1 keeps them apart from the date compiled into cake
        .env("CAKE_TEST_GRANT_NOT_BEFORE", "1")
        .env_remove("CAKE_SE_SIGNER")
        .env_remove("CAKE_SIGN_ORIGIN")
        .env_remove("CAKE_SIGN_URL")
        .env_remove("CAKE_TEST_ROOT_SPKI");
    for (k, v) in env {
        c.env(k, v);
    }
    c.args(["land", "--plan", "plan.toml", "--pins", "cake.pins"])
        .args(["--github", "gh", "--github-repo", repo, "--apply"])
        .args(["--sign-wait", "0"])
        .arg("--state")
        .arg(w.dir.join("state"))
        .args(more)
        .output()
        .unwrap()
}

/// An executable script, safe to run at once (see the ETXTBSY note in `world`).
fn script(w: &World, name: &str, body: &str) -> String {
    let p = w.dir.join(name);
    std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    for _ in 0..200 {
        match Command::new(&p).output() {
            Err(e) if e.raw_os_error() == Some(26) => {
                std::thread::sleep(std::time::Duration::from_millis(10))
            }
            _ => break,
        }
    }
    p.to_string_lossy().to_string()
}

/// What cake asks Bobby to sign for this world's PR on `repo`.
fn statement(repo: &str) -> cake_sign::Statement {
    cake_sign::Statement::new(repo, 2, HEAD, "squash", "main", false).unwrap()
}

fn audit(w: &World) -> String {
    std::fs::read_to_string(w.dir.join("state/land-audit.jsonl")).unwrap_or_default()
}

fn merges(w: &World) -> usize {
    std::fs::read_to_string(&w.log)
        .unwrap_or_default()
        .lines()
        .filter(|l| l.contains("-X PUT"))
        .count()
}

/// GitHub accepts the merge and never says merged or failed: cake stops asking and exits
/// non-zero, so a script cannot read a merge that is still pending as landed. The audit line says
/// `pending`, not `merged`.
#[test]
fn a_merge_github_never_finishes_exits_non_zero_and_is_recorded_as_pending() {
    let w = world_at("o/r");
    std::fs::write(w.dir.join("stays-pending"), "").unwrap();
    let o = land_signing(&w, "o/r", &[("CAKE_LAND_POLL_MS", "1")]);
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(!o.status.success(), "a pending merge exited 0: {err}");
    assert!(err.contains("had not finished it") && err.contains("the landing did not merge"), "{err}");
    assert_eq!(merges(&w), 1);
    let asks = std::fs::read_to_string(&w.log).unwrap().lines().filter(|l| l.contains("merge-async/u1")).count();
    assert_eq!(asks, 30, "cake asks 30 times before it stops");
    assert!(audit(&w).contains("\"status\":\"pending\"") && !audit(&w).contains("\"status\":\"merged\""), "{}", audit(&w));
}

/// The harness itself: on a repository no gate covers, the green pinned PR lands.
#[test]
fn a_green_pinned_pr_lands_where_no_gate_applies() {
    let w = world_at("o/r");
    let o = land(&w, "o/r");
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(merges(&w), 1);
}

/// Whose repository it is comes from GitHub, not from the argument: a name GitHub answers under
/// (a renamed or transferred repository's old one) for a pull request that is empathic's is held
/// to the gate, and so is an argument that is not plainly `owner/name`.
#[test]
fn another_name_for_an_empathic_repository_lands_nothing_unsigned() {
    for repo in ["o/r", "o/r/../../empathic/toolpath", "o/r?x=1"] {
        let w = world();
        let o = land(&w, repo);
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(!o.status.success(), "{repo} landed without a signature");
        assert!(err.contains("without Bobby's signature"), "{repo}: {err}");
        assert_eq!(merges(&w), 0, "{repo}: a merge was sent");
    }
}

/// Not knowing whose repository it is, is not a way around the gate: if GitHub's answer for the
/// pull request cannot be read, or does not name its repository, nothing lands unsigned, even
/// under an argument that names no gated owner.
#[test]
fn a_pull_request_github_does_not_describe_lands_nothing_unsigned() {
    // the read fails outright: GitHub answers the pull request with a 500, which is an error to
    // cake's reader (an answer of 200 with no body is not: that is the next case)
    let w = world_at("o/r");
    std::fs::write(w.dir.join("read-fails"), "").unwrap();
    let o = land(&w, "o/r");
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(!o.status.success(), "landed with the pull request unread");
    assert!(err.contains("without Bobby's signature"), "{err}");
    assert_eq!(merges(&w), 0);
    // the read answers with nothing in it
    let w = world_at("o/r");
    std::fs::remove_file(w.dir.join("pr.json")).unwrap();
    let o = land(&w, "o/r");
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(!o.status.success(), "landed with an empty answer");
    assert!(err.contains("without Bobby's signature"), "{err}");
    assert_eq!(merges(&w), 0);
    // the read answers, without saying whose repository it is
    let w = world_at("o/r");
    let p = w.dir.join("pr.json");
    let mut pr: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
    pr["base"]["repo"] = serde_json::Value::Null;
    std::fs::write(&p, pr.to_string()).unwrap();
    let o = land(&w, "o/r");
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(!o.status.success(), "landed with the repository unnamed");
    assert!(err.contains("without Bobby's signature"), "{err}");
    assert_eq!(merges(&w), 0);
}

/// GitHub names a repository without regard to case, so `Empathic/Toolpath` is empathic's: no
/// merge without Bobby's signature, as for `empathic/toolpath`. With no signer and no sign page
/// there is nothing to sign with, and the refusal is on the audit line.
#[test]
fn empathic_lands_nothing_unsigned_however_the_owner_is_cased() {
    for repo in ["empathic/toolpath", "Empathic/toolpath", "EMPATHIC/Toolpath"] {
        let w = world();
        let o = land(&w, repo);
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(!o.status.success(), "{repo} landed without a signature");
        assert!(err.contains("without Bobby's signature"), "{repo}: {err}");
        // the same words whatever the casing: the text is of the lowercased repository
        assert!(err.contains(&statement("empathic/toolpath").text()), "{repo}: {err}");
        assert_eq!(merges(&w), 0, "{repo}: a merge was sent");
        assert!(audit(&w).contains("\"status\":\"refused\""), "{}", audit(&w));
    }
}

/// The retired flag is not a second way in: a chitin message id on the command line counts for
/// nothing.
#[test]
fn the_old_merge_approval_flag_lands_nothing() {
    let w = world();
    let o = Command::new(env!("CARGO_BIN_EXE_cake"))
        .current_dir(&w.dir)
        .env("XDG_STATE_HOME", w.dir.join("xdg-state"))
        .env("CAKE_GH", &w.gh)
        .env("CAKE_SIGN_SEAT", w.dir.join("no-seat.json"))
        .env_remove("CAKE_SE_SIGNER")
        .env_remove("CAKE_SIGN_ORIGIN")
        .args(["land", "--plan", "plan.toml", "--pins", "cake.pins", "--github", "gh"])
        .args(["--github-repo", "empathic/toolpath", "--apply", "--sign-wait", "0"])
        .args(["--merge-approval", "928721ac-25e8-4cad-8da8-c3824685f715", "--state"])
        .arg(w.dir.join("state"))
        .output()
        .unwrap();
    assert!(!o.status.success());
    assert_eq!(merges(&w), 0);
}

/// An agent can point cake at any signer program. One that answers with a well-formed signature
/// that is not Bobby's lands nothing: the answer is checked against the key compiled into cake.
#[test]
fn a_signer_that_is_not_bobbys_key_lands_nothing() {
    let w = world();
    // a parseable DER ECDSA signature (r = 1, s = 1)
    let yes = script(&w, "yes-signer", "cat > /dev/null; echo MAYCAQECAQE=");
    let o = land_signing(&w, "empathic/toolpath", &[("CAKE_SE_SIGNER", &yes)]);
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(!o.status.success(), "landed on a signature that is not Bobby's");
    assert!(err.contains("not with Bobby's signature"), "{err}");
    assert_eq!(merges(&w), 0);
    // nor does a signer that just says yes
    let w = world();
    let yes = script(&w, "yes-signer", "cat > /dev/null; echo yes");
    let o = land_signing(&w, "empathic/toolpath", &[("CAKE_SE_SIGNER", &yes)]);
    assert!(!o.status.success());
    assert_eq!(merges(&w), 0);
}

/// Touch ID cancelled (the signer's exit 2) where no passkey grant counts (none can here: only
/// Bobby's real key signs one): cake prints the text, offers NO link that would lead to a
/// signature it refuses, says what renews the grant, and sends nothing.
#[cfg(feature = "passkey")]
#[test]
fn a_cancelled_touch_id_with_no_passkey_grant_gives_no_link_and_sends_nothing() {
    let w = world();
    let cancel = script(&w, "cancel-signer", "cat > /dev/null; echo 'not signed: Authentication canceled.' >&2; exit 2");
    let o = land_signing(
        &w,
        "empathic/toolpath",
        &[("CAKE_SE_SIGNER", &cancel), ("CAKE_SIGN_ORIGIN", "https://sign.example.test")],
    );
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(!o.status.success());
    assert!(err.contains(&statement("empathic/toolpath").text()), "{err}");
    assert!(err.contains("no passkey grant") && err.contains("cake passkeys grant"), "{err}");
    assert_eq!(err.matches("https://").count(), 0, "{err}");
    assert_eq!(merges(&w), 0);
}

/// The packaged cake signs with Touch ID only. Touch ID cancelled (the signer's exit 2), with a
/// sign page configured, under `--sign auto` and `--sign passkey`: no link, no request file,
/// nothing sent.
#[cfg(not(feature = "passkey"))]
#[test]
fn a_cancelled_touch_id_fails_closed_with_no_link() {
    for sign in ["auto", "passkey"] {
        let w = world();
        let cancel = script(&w, "cancel-signer", "cat > /dev/null; echo 'not signed: Authentication canceled.' >&2; exit 2");
        let o = land_signing_with(
            &w,
            "empathic/toolpath",
            &[("CAKE_SE_SIGNER", &cancel), ("CAKE_SIGN_ORIGIN", "https://sign.example.test")],
            &["--sign", sign],
        );
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(!o.status.success(), "{sign}");
        assert!(err.contains("Touch ID only"), "{sign}: {err}");
        assert_eq!(err.matches("https://").count(), 0, "{sign}: {err}");
        assert!(!w.dir.join("state/land-sign").exists(), "{sign}: a request was written");
        assert_eq!(merges(&w), 0, "{sign}");
    }
}

/// The packaged cake has no sign page to serve and no passkey grant to read or sign.
#[cfg(not(feature = "passkey"))]
#[test]
fn the_sign_page_and_the_grant_do_not_start() {
    let d = tempfile::tempdir().unwrap();
    let verbs: [&[&str]; 3] = [
        &["serve", "sign", "--listen", "127.0.0.1:0", "--login", "someone@example.test"],
        &["passkeys"],
        &["passkeys", "grant", "--all"],
    ];
    for args in verbs {
        let o = Command::new(env!("CARGO_BIN_EXE_cake"))
            .current_dir(d.path())
            .args(args)
            .env("CAKE_SIGN_SEAT", d.path().join("no-seat.json"))
            .env("CAKE_SIGN_GRANT", d.path().join("grant.json"))
            .env_remove("CAKE_SE_SIGNER")
            .output()
            .unwrap();
        assert!(!o.status.success(), "{args:?}");
        assert!(String::from_utf8_lossy(&o.stderr).contains("Touch ID only"), "{args:?}: {o:?}");
    }
}

/// A file dropped where the sign page stores passkey signatures, by someone with no passkey,
/// lands nothing.
#[test]
fn an_agent_written_signature_file_lands_nothing() {
    let w = world();
    let st = statement("empathic/toolpath");
    let p = w.dir.join("state/land-sign");
    std::fs::create_dir_all(&p).unwrap();
    std::fs::write(
        p.join(format!("{}.passkey.json", st.id())),
        r#"{"iat":1,"assertion":{"id":"approved","ad":"","cd":"","s":""}}"#,
    )
    .unwrap();
    let o = land_signing(&w, "empathic/toolpath", &[("CAKE_SIGN_ORIGIN", "https://sign.example.test")]);
    assert!(!o.status.success());
    // a passkey build reads the file and refuses it; the packaged one does not read it at all
    let want = if cfg!(feature = "passkey") { "refused" } else { "Touch ID only" };
    assert!(String::from_utf8_lossy(&o.stderr).contains(want));
    assert_eq!(merges(&w), 0);
}

fn git(d: &Path, args: &[&str]) -> String {
    let o = Command::new("git").arg("-C").arg(d).args(args).output().unwrap();
    assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8(o.stdout).unwrap()
}

/// [`world`] whose wip asks for typed words (`cake_core::words`) and whose main does not yet, with an
/// intent, its words and a template box; its pull request says what cake derives.
fn typed_world(repo: &str) -> World {
    use serde_json::json;
    let w = world_at(repo);
    let put = |name: &str, text: &str| {
        std::fs::create_dir_all(w.dir.join(name).parent().unwrap()).unwrap();
        std::fs::write(w.dir.join(name), text).unwrap();
    };
    git(&w.dir, &["init", "-q", "-b", "main"]);
    git(&w.dir, &["config", "user.email", "t@example.com"]);
    git(&w.dir, &["config", "user.name", "t"]);
    put("a.txt", "one\n");
    put(".github/pull_request_template.md", "- [ ] signed\n");
    git(&w.dir, &["add", "a.txt", ".github"]);
    git(&w.dir, &["commit", "-qm", "base"]);
    git(&w.dir, &["checkout", "-qb", "wip"]);
    put("a.txt", "two\n");
    put("cake/pr-text.toml", "record = \"pr-words/v1\"\n");
    let mut intent = json!({"metabox": "1", "type": "annotation", "subject": "a.txt", "issuer": "mailto:t@example.com",
        "created_at": "2026-12-02T00:00:00Z", "body": {"kind": "intent", "summary": "the list shows ten rows"}});
    intent["id"] = json!(cake_core::words::record_id(&intent));
    put(".qual", &intent.to_string());
    let words = json!({"change": "feat", "scope": "list", "title": "shorten the list",
        "why": "The list ran off the page.", "references": intent["id"]});
    put("words.json", &words.to_string());
    put("t.toml", "agent_names = [\"orrery\"]\n");
    put("plan.toml", "[meta]\nbase='main'\n[[slice]]\nid='one'\ntake=['a.txt']\n[fridge]\ntake=[]\nnever=['.qual','cake/pr-text.toml']\n");
    let add = ["pr-words", "words.json", "--issuer", "mailto:t@example.com", "--targets", "t.toml", "--apply"];
    // who wrote it is said: left out or unknown, nothing is written
    let kinds: [&[&str]; 3] = [&[], &["--issuer-type"], &["--issuer-type", "robot"]];
    for kind in kinds {
        let o = cake(&w, &[&add[..], kind].concat());
        assert!(!o.status.success() && String::from_utf8_lossy(&o.stderr).contains("--issuer-type human|ai"), "{kind:?}");
        assert_eq!(std::fs::read_to_string(w.dir.join(".qual")).unwrap(), intent.to_string());
    }
    let o = cake(&w, &[&add[..], &["--issuer-type", "ai"]].concat());
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    git(&w.dir, &["add", "a.txt", ".qual", "cake"]);
    git(&w.dir, &["commit", "-qm", "wip"]);
    let text = derived(&w);
    says(&w, text["title"].as_str().unwrap(), text["body"].as_str().unwrap());
    w
}

fn cake(w: &World, args: &[&str]) -> std::process::Output {
    let mut c = Command::new(env!("CARGO_BIN_EXE_cake"));
    c.current_dir(&w.dir).env("XDG_STATE_HOME", w.dir.join("xdg-state")).env("CAKE_GH", &w.gh);
    c.args(args).output().unwrap()
}

const SERVE: [&str; 9] = ["serve", "pr", "--github-repo", "o/r", "--plan", "plan.toml", "--wip", "wip", "--targets"];

/// What cake derives for the one slice.
fn derived(w: &World) -> serde_json::Value {
    let o = cake(w, &[&SERVE[..], &["t.toml", "--dry-run", "--json"]].concat());
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    serde_json::from_slice::<serde_json::Value>(&o.stdout).unwrap()["bodies"][0].clone()
}

/// The pull request on GitHub has this title and description.
fn says(w: &World, title: &str, body: &str) {
    let mut pr: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(w.dir.join("pr.json")).unwrap()).unwrap();
    (pr["title"], pr["body"]) = (title.into(), body.into());
    std::fs::write(w.dir.join("pulls.json"), format!("[{pr}]")).unwrap();
    std::fs::write(w.dir.join("pr.json"), pr.to_string()).unwrap();
}

const TYPED: [&str; 4] = ["--wip", "wip", "--targets", "t.toml"];

#[test]
fn the_pull_request_the_slices_commit_and_the_squash_say_the_same_checked_words() {
    let w = typed_world("o/r");
    let text = derived(&w);
    assert_eq!(text["title"], "feat(list): shorten the list");
    assert!(text["body"].as_str().unwrap().contains("\n\n- [ ] signed\n\n"), "{text}");
    // the dry run shows the object they are views of, canonical, and that text's hash
    let canon = text["pull_request_canonical"].as_str().unwrap();
    assert_eq!(canon, cake_core::words::canonical(&text["pull_request"]));
    assert_eq!(text["pull_request_sha256"], cake_core::pins::sha256(canon));
    let o = cake(&w, &[&SERVE[..], &["t.toml", "--dry-run"]].concat());
    let said = String::from_utf8_lossy(&o.stdout).to_string();
    let line = said.lines().find(|l| l.starts_with("pull request one: sha256 ")).unwrap();
    assert!(line.contains(&cake_core::pins::sha256(canon)) && line.contains("not of what GitHub is sent"), "{line}");
    assert!(line.contains("plan_sha256") && said.contains(&format!("{line}\n{canon}\n")), "{said}");
    let words = "The list ran off the page.\n\nthe list shows ten rows.";
    let o = cake(&w, &["bake", "--apply", "--plan", "plan.toml", "--wip", "wip", "--targets", "t.toml"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let slice = git(&w.dir, &["log", "-1", "--format=%B", "cake/one"]);
    assert_eq!(slice.trim_end(), format!("feat(list): shorten the list\n\n{words}\n\nCake-Slice: one"));
    // a person ticked the box: it lands, and the squash does not say so
    says(&w, "feat(list): shorten the list", &text["body"].as_str().unwrap().replace("[ ]", "[x]"));
    let o = land_signing_with(&w, "o/r", &[], &TYPED);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let sent: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(w.dir.join("merge-body.json")).unwrap()).unwrap();
    assert_eq!(sent["commit_title"], "feat(list): shorten the list (#2)");
    assert_eq!(sent["commit_message"], words);
}

#[test]
fn typed_words_send_nothing_when_edited_unchecked_or_without_the_label() {
    let w = typed_world("o/r");
    let body = derived(&w)["body"].as_str().unwrap().to_string();
    let refused = |o: std::process::Output, says: &str| {
        let err = String::from_utf8_lossy(&o.stderr).to_string();
        assert!(!o.status.success() && err.contains(says), "{says}: {err}");
        let log = std::fs::read_to_string(&w.log).unwrap_or_default();
        assert!(!["POST", "PUT", "PATCH"].iter().any(|m| log.contains(&format!("-X {m}"))), "{log}");
    };
    // the stand-in GitHub has no labels
    refused(cake(&w, &[&SERVE[..], &["t.toml", "--github", "gh"]].concat()), "has no `cake` label");
    refused(land_signing_with(&w, "o/r", &[], &["--wip", "main"]), "derived from typed words");
    std::fs::write(w.dir.join("none.toml"), "").unwrap();
    refused(land_signing_with(&w, "o/r", &[], &["--wip", "wip", "--targets", "none.toml"]), "no agent names");
    std::fs::write(w.dir.join("named.toml"), "agent_names = [\"page\"]\n").unwrap();
    refused(land_signing_with(&w, "o/r", &[], &["--wip", "wip", "--targets", "named.toml"]), "its words name an agent");
    refused(cake(&w, &["bake", "--apply", "--plan", "plan.toml", "--wip", "wip", "--targets", "named.toml"]), "no branch was written");
    refused(cake(&w, &["plate", "one", "--plan", "plan.toml", "--wip", "wip", "--targets", "named.toml"]), "not plated");
    says(&w, "feat(list): shorten the list", &body.replace("ran off", "fell off"));
    refused(cake(&w, &[&SERVE[..], &["t.toml", "--github", "gh", "--update"]].concat()), "then send with --expect-plan");
    refused(land_signing_with(&w, "o/r", &[], &TYPED), "its description on GitHub is not what its records say");
    let stack = body.lines().find(|l| l.starts_with("Stack: ")).unwrap();
    says(&w, "feat(list): shorten the list", &body.replace(stack, "Stack: closes #12"));
    refused(land_signing_with(&w, "o/r", &[], &TYPED), "its description on GitHub is not what its records say");
    // an app's footer is not compared, and may not close an issue
    let footer = |text: &str| format!("{body}\n<!-- app:footer -->\n{text}\n<!-- /app:footer -->");
    says(&w, "feat(list): shorten the list", &footer("Closes #4321"));
    let o = land_signing_with(&w, "o/r", &[], &TYPED);
    assert!(!String::from_utf8_lossy(&o.stderr).contains("4321"), "the refusal prints the text");
    refused(o, "app footer has a closing keyword before an issue number");
    // any other footer lands, and so does a stack that moved since cake sent the line
    says(&w, "feat(list): shorten the list", &footer("Preview of #4321").replace(stack, "Stack: on #9, under #12."));
    let o = land_signing_with(&w, "o/r", &[], &TYPED);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
}

/// The pull request's description with no line that shows it is derived from typed words.
fn unmarked(w: &World) {
    let body = derived(w)["body"].as_str().unwrap().to_string();
    let rest: Vec<&str> = body.lines().filter(|l| !l.starts_with(cake_core::words::RECORDS)).collect();
    assert_ne!(rest.len(), body.lines().count());
    says(w, "feat(list): shorten the list", &rest.join("\n"));
}

/// Where neither the wip nor its base shows here that typed words are asked for, for whatever reason,
/// the trunk on GitHub is asked.
#[test]
fn a_landing_that_does_not_find_the_file_here_asks_the_trunk() {
    let w = typed_world("o/r");
    unmarked(&w);
    git(&w.dir, &["checkout", "-q", "main"]);
    let refs = w.dir.join(".git/refs/heads");
    std::fs::write(refs.join("gone"), format!("{}\n", "1".repeat(40))).unwrap();
    std::fs::write(refs.join("garbage"), "not a commit\n").unwrap();
    std::fs::create_dir(w.dir.join("broken")).unwrap();
    std::fs::write(w.dir.join("broken/.git"), "gitdir: /nowhere\n").unwrap();
    std::fs::write(w.dir.join("asks"), "HTTP/2.0 200 OK\n\n{\"type\":\"file\"}").unwrap();
    let absent = "2".repeat(40);
    let cases: [&[&str]; 7] = [
        // the checkout is main, which is older than the file
        &[],
        &["--wip", "main"],
        &["--wip", "nowhere"],
        &["--wip", "gone"],
        &["--wip", "garbage"],
        &["--wip", &absent],
        &["--repo", "broken", "--wip", "wip"],
    ];
    for more in cases {
        let _ = std::fs::remove_file(&w.log);
        let o = land_signing_with(&w, "o/r", &[], more);
        let err = String::from_utf8_lossy(&o.stderr).to_string();
        assert!(!o.status.success() && err.contains("fetch, stand the wip and land from it"), "{more:?}: {err}");
        assert_eq!(err.contains("cannot be read"), !more.is_empty() && more != ["--wip", "main"], "{more:?}: {err}");
        let log = std::fs::read_to_string(&w.log).unwrap();
        assert!(log.contains("contents/cake/pr-text.toml?ref=main") && !log.contains("-X P"), "{more:?}: {log}");
    }
    // a repository that does not ask lands as before, whatever is wrong with the wip here
    std::fs::remove_file(w.dir.join("asks")).unwrap();
    let o = land_signing_with(&w, "o/r", &[], &["--wip", "nowhere"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(merges(&w), 1);
}

/// Main has the file, so a checkout of main is typed too; it does not have the slice.
#[test]
fn a_typed_landing_needs_a_wip_that_has_the_slice() {
    let w = typed_world("o/r");
    let config = std::fs::read_to_string(w.dir.join("cake/pr-text.toml")).unwrap();
    git(&w.dir, &["checkout", "-q", "main"]);
    std::fs::create_dir_all(w.dir.join("cake")).unwrap();
    std::fs::write(w.dir.join("cake/pr-text.toml"), config).unwrap();
    git(&w.dir, &["add", "cake"]);
    git(&w.dir, &["commit", "-qm", "ask for typed words"]);
    let o = land_signing_with(&w, "o/r", &[], &["--wip", "main", "--targets", "t.toml"]);
    let err = String::from_utf8_lossy(&o.stderr).to_string();
    assert!(!o.status.success() && err.contains("this wip does not have slice one; land it from its wip"), "{err}");
    let log = std::fs::read_to_string(&w.log).unwrap();
    assert!(!log.contains("-X P") && !log.contains("contents/"), "{log}");
    // a wip that deletes the file is held to the words until that lands
    git(&w.dir, &["checkout", "-q", "wip"]);
    git(&w.dir, &["merge", "-q", "--no-edit", "main"]);
    git(&w.dir, &["rm", "-q", "cake/pr-text.toml"]);
    git(&w.dir, &["commit", "-qm", "wip: stop asking"]);
    let body = derived(&w)["body"].as_str().unwrap().to_string();
    says(&w, "feat(list): shorten the list", &body.replace("ran off", "fell off"));
    let o = land_signing_with(&w, "o/r", &[], &TYPED);
    let err = String::from_utf8_lossy(&o.stderr).to_string();
    assert!(!o.status.success() && err.contains("is not what its records say"), "{err}");
    assert_eq!(merges(&w), 0);
}

#[test]
fn an_empty_wip_is_refused_before_anything_is_asked() {
    let w = typed_world("o/r");
    let o = land_signing_with(&w, "o/r", &[], &["--wip", ""]);
    let err = String::from_utf8_lossy(&o.stderr).to_string();
    assert!(!o.status.success() && err.contains("--wip is given without a value"), "{err}");
    assert!(!w.log.exists());
}

/// Only a plain no from GitHub lands a pull request with no typed words.
#[test]
fn github_saying_nothing_on_typed_words_is_not_a_no() {
    let w = world_at("o/r");
    let o = land(&w, "o/r");
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(merges(&w), 1);
    assert!(std::fs::read_to_string(&w.log).unwrap().contains("contents/cake/pr-text.toml?ref=main"));
    for (answer, says) in [
        ("HTTP/2.0 404 Not Found\n\n{\"message\":\"No commit found for the ref main\"}", "No commit found"),
        ("HTTP/2.0 403 Forbidden\n\n{\"message\":\"no\"}", "-> 403"),
        ("HTTP/2.0 500 Internal Server Error\n\n{\"message\":\"no\"}", "-> 500"),
    ] {
        let w = world_at("o/r");
        std::fs::write(w.dir.join("asks"), answer).unwrap();
        let o = land_signing_with(&w, "o/r", &[], &["--wip", "wip/x"]);
        let err = String::from_utf8_lossy(&o.stderr).to_string();
        assert!(!o.status.success() && err.contains(says), "{says}: {err}");
        assert!(err.contains("GitHub gave no answer") && err.contains("try again"), "{says}: {err}");
        assert_eq!(merges(&w), 0, "{says}");
    }
}

/// With test keys standing in for Bobby's (a `test-signers` build; the packaged binary has only
/// his real key): the whole path, signature to merge.
#[cfg(feature = "test-signers")]
mod signed {
    use super::*;
    use cake_sign::testkey;

    const ROOT: [u8; 32] = [7; 32];
    const OTHER: [u8; 32] = [9; 32];
    const PASS: [u8; 32] = [11; 32];
    const ORIGIN: &str = "https://sign.example.test";

    fn signer(w: &World, key: &[u8; 32]) -> String {
        let hex: String = key.iter().map(|b| format!("{b:02x}")).collect();
        script(w, "signer", &format!("[ \"$1\" = sign ] || exit 0\nexec '{}' __test-sign {hex}", env!("CARGO_BIN_EXE_cake")))
    }

    /// One command: the text is shown, the (stand-in) Touch ID signs it, cake verifies and lands.
    #[test]
    fn bobbys_touch_id_signature_lands_it() {
        let w = world();
        let (s, root) = (signer(&w, &ROOT), testkey::spki(&ROOT));
        let o = land_signing(&w, "empathic/toolpath", &[("CAKE_SE_SIGNER", &s), ("CAKE_TEST_ROOT_SPKI", &root)]);
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(o.status.success(), "{err}");
        assert!(err.contains(&statement("empathic/toolpath").text()), "{err}");
        assert_eq!(merges(&w), 1);
        let a = audit(&w);
        assert!(a.contains("\"merge_signature\"") && a.contains("touch-id:"), "{a}");
        assert!(a.contains("\"status\":\"merged\""), "{a}");
        assert!(!a.contains("off_signed_base"), "{a}");
        // the squash commit's message names the signature, and carries no passkey notice
        let sent = std::fs::read_to_string(w.dir.join("merge-body.json")).unwrap();
        assert!(sent.contains("Landed by cake land on Bobby's touch-id signature") && !sent.contains("NOTICE"), "{sent}");
    }

    /// Typed words: the signing notice follows the checked words, and names no private path.
    #[test]
    fn the_signing_notice_is_kept_after_typed_words() {
        let w = typed_world("empathic/toolpath");
        let (s, root) = (signer(&w, &ROOT), testkey::spki(&ROOT));
        let env = [("CAKE_SE_SIGNER", s.as_str()), ("CAKE_TEST_ROOT_SPKI", root.as_str())];
        let o = land_signing_with(&w, "empathic/toolpath", &env, &TYPED);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        let sent: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(w.dir.join("merge-body.json")).unwrap()).unwrap();
        let msg = sent["commit_message"].as_str().unwrap();
        let notice = "The list ran off the page.\n\nthe list shows ten rows.\n\nLanded by cake land on Bobby's touch-id signature ";
        assert!(msg.starts_with(notice) && msg.ends_with("Audit: cake's audit log."), "{msg}");
    }

    /// `sha` pins the head, not the base: a base changed in the moment between cake's last look
    /// and GitHub's merge cannot be refused any more. cake reads the pull request after the
    /// merge and says, on stderr and in the audit line, that it landed off the signed base.
    #[test]
    fn a_merge_that_landed_off_the_signed_base_is_said_so_in_the_audit_line() {
        let w = world();
        let mut after: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(w.dir.join("pr.json")).unwrap()).unwrap();
        after["base"]["ref"] = "release".into();
        after["merged_at"] = "2026-12-08T00:00:00Z".into();
        // the stand-in GitHub swaps this in as it accepts the merge
        std::fs::write(w.dir.join("after-merge.json"), after.to_string()).unwrap();
        let (s, root) = (signer(&w, &ROOT), testkey::spki(&ROOT));
        let o = land_signing(&w, "empathic/toolpath", &[("CAKE_SE_SIGNER", &s), ("CAKE_TEST_ROOT_SPKI", &root)]);
        let err = String::from_utf8_lossy(&o.stderr);
        assert_eq!(merges(&w), 1, "{err}");
        assert!(err.contains("MERGED OFF THE SIGNED BASE"), "{err}");
        let a = audit(&w);
        assert!(a.contains("\"off_signed_base\"") && a.contains("`release`"), "{a}");
    }

    /// A pull request that cannot be read back after the merge is not reported as merged off the
    /// signed base: cake does not know, and says that instead, on stderr and in the audit line.
    #[test]
    fn a_base_that_cannot_be_read_after_the_merge_is_said_to_be_unchecked_not_off() {
        let w = world();
        // the stand-in GitHub answers the pull request with a 500 from the merge on
        std::fs::write(w.dir.join("read-fails-after-merge"), "").unwrap();
        let (s, root) = (signer(&w, &ROOT), testkey::spki(&ROOT));
        let o = land_signing(&w, "empathic/toolpath", &[("CAKE_SE_SIGNER", &s), ("CAKE_TEST_ROOT_SPKI", &root)]);
        let err = String::from_utf8_lossy(&o.stderr);
        assert_eq!(merges(&w), 1, "{err}");
        assert!(!err.contains("MERGED OFF THE SIGNED BASE"), "{err}");
        assert!(err.contains("could not be read afterwards"), "{err}");
        let a = audit(&w);
        assert!(a.contains("\"signed_base_unchecked\"") && !a.contains("off_signed_base"), "{a}");
    }

    /// The same signer program holding any other key: refused, nothing sent.
    #[test]
    fn a_touch_id_signature_by_another_key_lands_nothing() {
        let w = world();
        let (s, root) = (signer(&w, &OTHER), testkey::spki(&ROOT));
        let o = land_signing(&w, "empathic/toolpath", &[("CAKE_SE_SIGNER", &s), ("CAKE_TEST_ROOT_SPKI", &root)]);
        assert!(!o.status.success());
        assert!(String::from_utf8_lossy(&o.stderr).contains("not with Bobby's signature"));
        assert_eq!(merges(&w), 0);
    }

    fn passkey_world() -> (World, cake_sign::Rp, String) {
        let w = world();
        let rp = cake_sign::Rp::of_origin(ORIGIN).unwrap();
        let c = testkey::credential(&ROOT, &PASS, &rp, "cred-1");
        let g = testkey::grant(&ROOT, &rp, std::slice::from_ref(&c), cake_sign::now() - 10, 90);
        cake_sign::write_grant(&w.dir.join("grant.json"), &g).unwrap();
        std::fs::write(w.dir.join("creds.json"), serde_json::json!({ "credentials": [c] }).to_string()).unwrap();
        (w, rp, testkey::spki(&ROOT))
    }

    /// What the sign page stores after a passkey tap over `signed`, filed for `for_st`.
    fn store(w: &World, rp: &cake_sign::Rp, key: &[u8; 32], signed: &cake_sign::Statement, for_st: &cake_sign::Statement) {
        let iat = cake_sign::now();
        let a = testkey::assertion(key, rp, "cred-1", &cake_sign::challenge(&signed.text(), iat), 5);
        cake_sign::write_proof(&w.dir.join("state"), &for_st.id(), &cake_sign::PasskeyProof { iat, assertion: a }).unwrap();
    }

    /// The packaged shape, with a test key as the root: a passkey signature that is Bobby's,
    /// fresh, under a grant and over exactly this landing lands nothing, whatever `--sign` says,
    /// and is not consumed.
    #[cfg(not(feature = "passkey"))]
    #[test]
    fn a_valid_passkey_signature_lands_nothing_without_the_passkey_build() {
        for sign in ["auto", "passkey"] {
            let (w, rp, root) = passkey_world();
            let st = statement("empathic/toolpath");
            store(&w, &rp, &PASS, &st, &st);
            let file = w.dir.join(format!("state/land-sign/{}.passkey.json", st.id()));
            let env = [("CAKE_SIGN_ORIGIN", ORIGIN), ("CAKE_TEST_ROOT_SPKI", root.as_str())];
            let o = land_signing_with(&w, "empathic/toolpath", &env, &["--sign", sign]);
            let err = String::from_utf8_lossy(&o.stderr);
            assert!(!o.status.success(), "{sign}: a passkey signature landed in a Touch ID only build");
            assert!(err.contains("Touch ID only"), "{sign}: {err}");
            assert_eq!(err.matches("https://").count(), 0, "{sign}: {err}");
            assert_eq!(merges(&w), 0, "{sign}");
            assert!(file.exists(), "{sign}: the stored signature was consumed");
        }
    }

    /// Away from the Mac: the passkey signature the sign page stored lands it, with no Touch ID.
    #[cfg(feature = "passkey")]
    #[test]
    fn bobbys_passkey_signature_lands_it_once() {
        let (w, rp, root) = passkey_world();
        let st = statement("empathic/toolpath");
        store(&w, &rp, &PASS, &st, &st);
        let env = [("CAKE_SIGN_ORIGIN", ORIGIN), ("CAKE_TEST_ROOT_SPKI", root.as_str())];
        let o = land_signing(&w, "empathic/toolpath", &env);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        assert_eq!(merges(&w), 1);
        assert!(audit(&w).contains("passkey:"), "{}", audit(&w));
        // every passkey landing says so, where it ran and in the audit line
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(err.contains("NOTICE: a passkey") && err.contains("test phone #") && err.contains("grant issued "), "{err}");
        assert!(audit(&w).contains("\"notice\":\"NOTICE: a passkey"), "{}", audit(&w));
        // and on main: the notice is in the squash commit's message
        let sent: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(w.dir.join("merge-body.json")).unwrap()).unwrap();
        let msg = sent["commit_message"].as_str().unwrap();
        assert!(msg.contains("Landed by cake land on Bobby's passkey signature"), "{msg}");
        assert!(msg.contains("\n\nNOTICE: a passkey, not Touch ID at this machine, approved this: ") && msg.contains("test phone #"), "{msg}");
        // used: the same signature does not land a second time
        let o = land_signing(&w, "empathic/toolpath", &env);
        assert!(!o.status.success());
        assert_eq!(merges(&w), 1);
    }

    /// Used means used: the stored signature put back where the sign page left it (a copy kept,
    /// a rename undone) does not land a second time.
    #[cfg(feature = "passkey")]
    #[test]
    fn a_passkey_signature_put_back_after_use_lands_nothing() {
        let (w, rp, root) = passkey_world();
        let st = statement("empathic/toolpath");
        store(&w, &rp, &PASS, &st, &st);
        let file = w.dir.join(format!("state/land-sign/{}.passkey.json", st.id()));
        let kept = std::fs::read(&file).unwrap();
        let env = [("CAKE_SIGN_ORIGIN", ORIGIN), ("CAKE_TEST_ROOT_SPKI", root.as_str())];
        assert!(land_signing(&w, "empathic/toolpath", &env).status.success());
        std::fs::write(&file, kept).unwrap();
        let o = land_signing(&w, "empathic/toolpath", &env);
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(!o.status.success());
        assert!(err.contains("already used"), "{err}");
        assert_eq!(merges(&w), 1);
    }

    /// A passkey signature is good for as long as the page's challenge is, five minutes, and no
    /// longer.
    #[cfg(feature = "passkey")]
    #[test]
    fn a_passkey_signature_older_than_five_minutes_lands_nothing() {
        let (w, rp, root) = passkey_world();
        let st = statement("empathic/toolpath");
        let iat = cake_sign::now() - 301;
        let a = testkey::assertion(&PASS, &rp, "cred-1", &cake_sign::challenge(&st.text(), iat), 5);
        cake_sign::write_proof(&w.dir.join("state"), &st.id(), &cake_sign::PasskeyProof { iat, assertion: a }).unwrap();
        let o = land_signing(&w, "empathic/toolpath", &[("CAKE_SIGN_ORIGIN", ORIGIN), ("CAKE_TEST_ROOT_SPKI", &root)]);
        assert!(!o.status.success());
        assert_eq!(merges(&w), 0);
    }

    /// The pull request is read again after the signature: one whose base (or head) changed while
    /// Bobby was signing is not the one he signed for, and nothing is sent.
    #[test]
    fn a_pull_request_changed_while_it_was_being_signed_lands_nothing() {
        for (field, to) in [("base", "release"), ("head", "0000000000000000000000000000000000000001")] {
            let w = world();
            let hex: String = ROOT.iter().map(|b| format!("{b:02x}")).collect();
            let (pr, key) = (w.dir.join("pr.json"), if field == "base" { "ref" } else { "sha" });
            let mut after: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&pr).unwrap()).unwrap();
            after[field][key] = to.into();
            std::fs::write(w.dir.join("after.json"), after.to_string()).unwrap();
            // signs honestly, and the pull request changes under it meanwhile
            let s = script(&w, "signer", &format!(
                "[ \"$1\" = sign ] || exit 0\ncp '{}' '{}'\nexec '{}' __test-sign {hex}",
                w.dir.join("after.json").display(), pr.display(), env!("CARGO_BIN_EXE_cake")
            ));
            let root = testkey::spki(&ROOT);
            let o = land_signing(&w, "empathic/toolpath", &[("CAKE_SE_SIGNER", &s), ("CAKE_TEST_ROOT_SPKI", &root)]);
            let err = String::from_utf8_lossy(&o.stderr);
            assert!(!o.status.success(), "{field}: landed");
            assert!(err.contains("changed after it was signed"), "{field}: {err}");
            assert_eq!(merges(&w), 0, "{field}");
            assert!(audit(&w).contains("\"status\":\"refused\""), "{}", audit(&w));
        }
    }

    /// Bobby's real passkey signature over another head, another repository, another PR, another
    /// base or a bypass of the branch's rules does not land this one, and neither does another
    /// key's over this one.
    #[cfg(feature = "passkey")]
    #[test]
    fn a_passkey_signature_over_anything_else_lands_nothing() {
        let this = statement("empathic/toolpath");
        let others = [
            cake_sign::Statement::new("empathic/toolpath", 2, "0000000000000000000000000000000000000001", "squash", "main", false).unwrap(),
            cake_sign::Statement::new("empathic/clax", 2, HEAD, "squash", "main", false).unwrap(),
            cake_sign::Statement::new("empathic/toolpath", 3, HEAD, "squash", "main", false).unwrap(),
            cake_sign::Statement::new("empathic/toolpath", 2, HEAD, "squash", "release", false).unwrap(),
            cake_sign::Statement::new("empathic/toolpath", 2, HEAD, "squash", "main", true).unwrap(),
        ];
        for other in &others {
            let (w, rp, root) = passkey_world();
            store(&w, &rp, &PASS, other, &this);
            let o = land_signing(&w, "empathic/toolpath", &[("CAKE_SIGN_ORIGIN", ORIGIN), ("CAKE_TEST_ROOT_SPKI", &root)]);
            let err = String::from_utf8_lossy(&o.stderr);
            assert!(!o.status.success(), "{other:?} landed");
            assert!(err.contains("different challenge"), "{other:?}: {err}");
            assert_eq!(merges(&w), 0, "{other:?}");
        }
        let (w, rp, root) = passkey_world();
        store(&w, &rp, &OTHER, &this, &this);
        let o = land_signing(&w, "empathic/toolpath", &[("CAKE_SIGN_ORIGIN", ORIGIN), ("CAKE_TEST_ROOT_SPKI", &root)]);
        assert!(!o.status.success());
        assert_eq!(merges(&w), 0);
    }

    /// Touch ID cancelled, and a grant that counts: the text and ONE https link, nothing sent.
    #[cfg(feature = "passkey")]
    #[test]
    fn a_cancelled_touch_id_gives_one_passkey_link_and_sends_nothing() {
        let (w, _, root) = passkey_world();
        let cancel = script(&w, "cancel-signer", "cat > /dev/null; echo 'not signed: Authentication canceled.' >&2; exit 2");
        let o = land_signing(
            &w,
            "empathic/toolpath",
            &[("CAKE_SE_SIGNER", &cancel), ("CAKE_SIGN_ORIGIN", ORIGIN), ("CAKE_TEST_ROOT_SPKI", &root)],
        );
        let err = String::from_utf8_lossy(&o.stderr);
        let st = statement("empathic/toolpath");
        assert!(!o.status.success());
        assert!(err.contains(&st.text()), "{err}");
        assert!(err.contains(&format!("{ORIGIN}/cake-sign/{}", st.id())), "{err}");
        assert_eq!(err.matches("https://").count(), 1, "{err}");
        assert_eq!(merges(&w), 0);
        assert_eq!(cake_sign::read_request(&w.dir.join("state"), &st.id()).unwrap().text, st.text());
    }

    /// A registered, endorsed passkey lands nothing by itself: without a grant, with one that
    /// expired, with one issued before the floor, with one for another passkey, with one an
    /// agent signed, and with one made to last longer than 90 days.
    #[cfg(feature = "passkey")]
    #[test]
    fn a_passkey_with_no_grant_that_counts_lands_nothing() {
        let now = cake_sign::now();
        let day = 86_400;
        type Make = Box<dyn Fn(&cake_sign::Rp, &cake_sign::Credential) -> cake_sign::Grant>;
        // why it is refused, the grant on disk, and the floor this cake holds grants to
        let grants: [(&str, Option<Make>, u64); 6] = [
            ("no passkey grant", None, 1),
            ("expired", Some(Box::new(move |rp, c| testkey::grant(&ROOT, rp, std::slice::from_ref(c), now - 91 * day, 90))), 1),
            ("revoked", Some(Box::new(move |rp, c| testkey::grant(&ROOT, rp, std::slice::from_ref(c), now - 10, 90))), now - 5),
            ("unknown passkey", Some(Box::new(move |rp, _| {
                let other = testkey::credential(&ROOT, &OTHER, rp, "cred-2");
                testkey::grant(&ROOT, rp, &[other], now - 10, 90)
            })), 1),
            ("not signed by Bobby's key", Some(Box::new(move |rp, c| testkey::grant(&OTHER, rp, std::slice::from_ref(c), now - 10, 90))), 1),
            ("longer than 90 days", Some(Box::new(move |rp, c| testkey::grant(&ROOT, rp, std::slice::from_ref(c), now - 10, 91))), 1),
        ];
        for (why, grant, floor) in grants {
            let (w, rp, root) = passkey_world();
            let c = testkey::credential(&ROOT, &PASS, &rp, "cred-1");
            match grant {
                None => std::fs::remove_file(w.dir.join("grant.json")).unwrap(),
                Some(g) => cake_sign::write_grant(&w.dir.join("grant.json"), &g(&rp, &c)).unwrap(),
            }
            let st = statement("empathic/toolpath");
            store(&w, &rp, &PASS, &st, &st);
            let floor = floor.to_string();
            let o = land_signing(
                &w,
                "empathic/toolpath",
                &[("CAKE_SIGN_ORIGIN", ORIGIN), ("CAKE_TEST_ROOT_SPKI", &root), ("CAKE_TEST_GRANT_NOT_BEFORE", &floor)],
            );
            let err = String::from_utf8_lossy(&o.stderr);
            assert!(!o.status.success(), "{why}: landed");
            assert!(err.contains(why), "{why}: {err}");
            assert_eq!(merges(&w), 0, "{why}");
        }
    }

    #[cfg(feature = "passkey")]
    fn passkeys(w: &World, env: &[(&str, &str)], args: &[&str]) -> std::process::Output {
        let mut c = Command::new(env!("CARGO_BIN_EXE_cake"));
        c.current_dir(&w.dir)
            .env("CAKE_SIGN_SEAT", w.dir.join("no-seat.json"))
            .env("CAKE_SIGN_CREDENTIALS", w.dir.join("creds.json"))
            .env("CAKE_SIGN_GRANT", w.dir.join("grant.json"))
            .env("CAKE_SIGN_ORIGIN", ORIGIN)
            .env("CAKE_TEST_GRANT_NOT_BEFORE", "1")
            .env_remove("CAKE_SE_SIGNER")
            .env_remove("CAKE_SIGN_URL");
        for (k, v) in env {
            c.env(k, v);
        }
        c.arg("passkeys").args(args).output().unwrap()
    }

    #[cfg(feature = "passkey")]
    fn grant_on_disk(w: &World) -> cake_sign::Grant {
        cake_sign::read_grant(&w.dir.join("grant.json")).unwrap()
    }

    /// The one step Bobby takes: `cake passkeys grant --all` asks the (stand-in) Touch ID once
    /// for every registered passkey and writes the grant; after that a plain `cake passkeys
    /// grant` renews it, and a passkey lands again.
    #[cfg(feature = "passkey")]
    #[test]
    fn one_touch_id_grants_the_registered_passkeys_and_a_passkey_lands_again() {
        let (w, rp, root) = passkey_world();
        std::fs::remove_file(w.dir.join("grant.json")).unwrap();
        let s = signer(&w, &ROOT);
        let env = [("CAKE_SE_SIGNER", s.as_str()), ("CAKE_TEST_ROOT_SPKI", root.as_str())];
        let o = passkeys(&w, &env, &[]);
        assert!(String::from_utf8_lossy(&o.stdout).contains("no passkey grant"), "{o:?}");
        // with no grant to renew, a plain `grant` asks nothing and says what to run
        let o = passkeys(&w, &env, &["grant"]);
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(!o.status.success() && err.contains("nothing was asked") && err.contains("--all"), "{err}");
        assert!(!w.dir.join("grant.json").exists());
        let o = passkeys(&w, &env, &["grant", "--all"]);
        let (out, err) = (String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
        assert!(o.status.success(), "{err}");
        assert!(err.contains("cake: 1 passkey may approve landing pull requests, never one bypassing branch rules: test phone #"), "{err}");
        assert!(err.contains("in the Touch ID prompt itself, not on this line") && err.contains(" UTC. No earlier grant counts. (") && err.contains(". From now, ") && err.contains("is this minute in UTC ("), "{err}");
        assert!(out.contains("Granted: 1 passkey(s) may approve a landing until") && out.contains(" UTC: test phone #"), "{out}");
        assert!(grant_on_disk(&w).text().chars().count() <= cake_sign::GRANT_TEXT_MAX);
        // the renewal: nothing named, the same passkey, and the text says nothing changed
        let o = passkeys(&w, &env, &["grant", "--days", "30"]);
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(o.status.success() && err.contains(". Same as grant of "), "{err}");
        let g = grant_on_disk(&w);
        assert_eq!(g.expires - g.issued, 30 * 86_400);
        let o = passkeys(&w, &env, &["status"]);
        let out = String::from_utf8_lossy(&o.stdout);
        assert!(out.contains("1 passkey(s) may approve a landing until") && out.contains(" days left; grant issued "), "{out}");
        let st = statement("empathic/toolpath");
        store(&w, &rp, &PASS, &st, &st);
        let o = land_signing(&w, "empathic/toolpath", &[("CAKE_SIGN_ORIGIN", ORIGIN), ("CAKE_TEST_ROOT_SPKI", &root)]);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        assert_eq!(merges(&w), 1);
    }

    /// A passkey Bobby dropped stays dropped through every later renewal, though chitin still
    /// holds it, endorsed; it comes back only by name. Two passkeys under one label are never
    /// granted together.
    #[cfg(feature = "passkey")]
    #[test]
    fn a_renewal_does_not_bring_back_a_dropped_passkey_and_one_label_names_one_passkey() {
        let (w, rp, root) = passkey_world();
        let phone = testkey::credential(&ROOT, &PASS, &rp, "cred-1");
        let tablet = testkey::labelled(&ROOT, &OTHER, &rp, "cred-2", "tablet");
        let write = |cs: &[&cake_sign::Credential]| {
            std::fs::write(w.dir.join("creds.json"), serde_json::json!({ "credentials": cs }).to_string()).unwrap()
        };
        write(&[&phone, &tablet]);
        let s = signer(&w, &ROOT);
        let env = [("CAKE_SE_SIGNER", s.as_str()), ("CAKE_TEST_ROOT_SPKI", root.as_str())];
        let named = |w: &World| -> Vec<String> { grant_on_disk(w).passkeys.iter().map(|p| p.id.clone()).collect() };
        // the grant on disk names the phone only: the tablet was registered and never granted
        let o = passkeys(&w, &env, &["grant"]);
        assert!(o.status.success(), "{o:?}");
        assert_eq!(named(&w), ["cred-1"]);
        // he adds the tablet by name, then drops it
        let o = passkeys(&w, &env, &["grant", "--add", "tablet"]);
        assert!(o.status.success() && String::from_utf8_lossy(&o.stderr).contains(". New: tablet #") && String::from_utf8_lossy(&o.stderr).contains(". Changes grant of "), "{o:?}");
        assert_eq!(named(&w), ["cred-1", "cred-2"]);
        let o = passkeys(&w, &env, &["grant", "--drop", "tablet"]);
        assert!(o.status.success() && String::from_utf8_lossy(&o.stderr).contains(". Dropped: tablet #"), "{o:?}");
        assert_eq!(named(&w), ["cred-1"]);
        // two routine renewals later the tablet is still out, and its passkey lands nothing
        for _ in 0..2 {
            let o = passkeys(&w, &env, &["grant"]);
            assert!(o.status.success() && String::from_utf8_lossy(&o.stderr).contains(". Same as grant of "), "{o:?}");
            assert_eq!(named(&w), ["cred-1"]);
        }
        // What a renewal cannot know: the grant file is the user's file, and an older grant
        // that names the tablet, put back in it, is the set a plain renewal takes. The text
        // Bobby is asked to sign then names two passkeys, the tablet among them, and says which
        // grant it renews by that grant's start, and that it is expired when it is. Nothing is
        // granted unless he signs that text.
        let current = std::fs::read(w.dir.join("grant.json")).unwrap();
        let day = 86_400;
        for (age, expired) in [(60 * day, ""), (91 * day, "expired ")] {
            let older = testkey::grant(&ROOT, &rp, &[phone.clone(), tablet.clone()], cake_sign::now() - age, 90);
            cake_sign::write_grant(&w.dir.join("grant.json"), &older).unwrap();
            let cancel = script(&w, "cancel-signer", "cat > /dev/null; exit 2");
            let o = passkeys(&w, &[("CAKE_SE_SIGNER", &cancel), ("CAKE_TEST_ROOT_SPKI", &root)], &["grant"]);
            let err = String::from_utf8_lossy(&o.stderr);
            assert!(!o.status.success() && err.contains("nothing changed"), "{err}");
            assert!(err.contains("cake: 2 passkeys may approve") && err.contains(", tablet #"), "{err}");
            let said = format!(". Same as {expired}grant of {}.", &cake_sign::stamp(older.issued)[..16]);
            assert!(err.contains(&said), "{said}: {err}");
        }
        std::fs::write(w.dir.join("grant.json"), &current).unwrap();
        let st = statement("empathic/toolpath");
        let iat = cake_sign::now();
        let a = testkey::assertion(&OTHER, &rp, "cred-2", &cake_sign::challenge(&st.text(), iat), 5);
        cake_sign::write_proof(&w.dir.join("state"), &st.id(), &cake_sign::PasskeyProof { iat, assertion: a }).unwrap();
        let o = land_signing(&w, "empathic/toolpath", &[("CAKE_SIGN_ORIGIN", ORIGIN), ("CAKE_TEST_ROOT_SPKI", &root)]);
        assert!(!o.status.success() && String::from_utf8_lossy(&o.stderr).contains("unknown passkey"), "{o:?}");
        assert_eq!(merges(&w), 0);
        // a second passkey registered under the phone's label: neither `--all` nor the label
        // grants the two together, and the grant on disk is left as it was
        let twin = testkey::labelled(&ROOT, &OTHER, &rp, "cred-3", "test phone");
        write(&[&phone, &tablet, &twin]);
        let before = std::fs::read(w.dir.join("grant.json")).unwrap();
        let o = passkeys(&w, &env, &["grant", "--all"]);
        assert!(!o.status.success() && String::from_utf8_lossy(&o.stderr).contains("same label"), "{o:?}");
        let o = passkeys(&w, &env, &["grant", "--add", "test phone"]);
        assert!(!o.status.success() && String::from_utf8_lossy(&o.stderr).contains("by its hash"), "{o:?}");
        assert_eq!(std::fs::read(w.dir.join("grant.json")).unwrap(), before);
        // a plain renewal still names the phone alone
        let o = passkeys(&w, &env, &["grant"]);
        assert!(o.status.success(), "{o:?}");
        assert_eq!(named(&w), ["cred-1"]);
    }

    /// A lost phone and its replacement, named alike. With the new phone's entry hidden from
    /// the credentials file, the label as cake shortens it, or any other short form, asks
    /// nothing and changes nothing; the hash names the one meant.
    #[cfg(feature = "passkey")]
    #[test]
    fn a_shortened_label_adds_no_passkey_and_the_hash_does() {
        let (w, rp, root) = passkey_world();
        let phone = testkey::credential(&ROOT, &PASS, &rp, "cred-1");
        let lost = testkey::labelled(&ROOT, &OTHER, &rp, "cred-2", "Bobby's iPhone 15");
        std::fs::write(w.dir.join("creds.json"), serde_json::json!({ "credentials": [phone, lost] }).to_string()).unwrap();
        let s = signer(&w, &ROOT);
        let env = [("CAKE_SE_SIGNER", s.as_str()), ("CAKE_TEST_ROOT_SPKI", root.as_str())];
        let before = std::fs::read(w.dir.join("grant.json")).unwrap();
        for word in ["Bobby's iPhone 1", "Bobby's ..one 15", "Bobby's iPhone 16"] {
            let o = passkeys(&w, &env, &["grant", "--add", word]);
            assert!(!o.status.success() && String::from_utf8_lossy(&o.stderr).contains("nothing was asked"), "{word}: {o:?}");
            assert_eq!(std::fs::read(w.dir.join("grant.json")).unwrap(), before);
        }
        let o = passkeys(&w, &env, &["grant", "--add", "Bobby's ..one 15"]);
        let err = String::from_utf8_lossy(&o.stderr).to_string();
        assert!(err.contains("as cake shortens it"), "{err}");
        let hash = err.split("'#").nth(1).unwrap()[..8].to_string();
        let o = passkeys(&w, &env, &["grant", "--add", &format!("#{hash}")]);
        assert!(o.status.success() && String::from_utf8_lossy(&o.stderr).contains(&format!(". New: Bobby's ..one 15 #{hash}")), "{o:?}");
        assert_eq!(grant_on_disk(&w).passkeys.iter().map(|p| p.id.clone()).collect::<Vec<_>>(), ["cred-1", "cred-2"]);
    }

    /// Revoking is raising the floor (in a release; here the test build's stand-in for it). It
    /// ends the grant on disk; deleting the grant file does not let anything start over below
    /// it; the older grant put back counts for nothing; the grant Bobby signs afterwards counts.
    #[cfg(feature = "passkey")]
    #[test]
    fn a_raised_floor_ends_the_grant_and_deleting_the_grant_file_does_not_undo_it() {
        let (w, rp, root) = passkey_world();
        let older = std::fs::read(w.dir.join("grant.json")).unwrap();
        let floor = cake_sign::now().to_string();
        let s = signer(&w, &ROOT);
        let land_env = [("CAKE_SIGN_ORIGIN", ORIGIN), ("CAKE_TEST_ROOT_SPKI", root.as_str()), ("CAKE_TEST_GRANT_NOT_BEFORE", floor.as_str())];
        let env = [("CAKE_SE_SIGNER", s.as_str()), ("CAKE_TEST_ROOT_SPKI", root.as_str()), ("CAKE_TEST_GRANT_NOT_BEFORE", floor.as_str())];
        let st = statement("empathic/toolpath");
        let refused = |w: &World| {
            store(w, &rp, &PASS, &st, &st);
            let o = land_signing(w, "empathic/toolpath", &land_env);
            let err = String::from_utf8_lossy(&o.stderr).to_string();
            assert!(!o.status.success() && err.contains("revoked"), "{err}");
            assert_eq!(merges(w), 0);
        };
        refused(&w);
        assert!(String::from_utf8_lossy(&passkeys(&w, &env, &["status"]).stdout).contains("revoked"));
        // a revoked grant is no set to renew: the passkeys must be named again
        let o = passkeys(&w, &env, &["grant"]);
        assert!(!o.status.success() && String::from_utf8_lossy(&o.stderr).contains("nothing was asked"), "{o:?}");
        // the file deleted: still nothing below the floor, and the next grant is dated now
        std::fs::remove_file(w.dir.join("grant.json")).unwrap();
        let o = passkeys(&w, &env, &["grant", "--all"]);
        assert!(o.status.success(), "{o:?}");
        let fresh = std::fs::read(w.dir.join("grant.json")).unwrap();
        assert!(grant_on_disk(&w).issued >= floor.parse::<u64>().unwrap());
        // the older grant put back in its place is as revoked as before
        std::fs::write(w.dir.join("grant.json"), &older).unwrap();
        refused(&w);
        // and the new one lands
        std::fs::write(w.dir.join("grant.json"), &fresh).unwrap();
        store(&w, &rp, &PASS, &st, &st);
        let o = land_signing(&w, "empathic/toolpath", &land_env);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        assert_eq!(merges(&w), 1);
    }

    /// Only Bobby's Touch ID grants: a signer with another key, a cancelled prompt and more than
    /// 90 days all leave the grant file as it was.
    #[cfg(feature = "passkey")]
    #[test]
    fn a_grant_bobby_did_not_sign_changes_nothing() {
        let (w, _, root) = passkey_world();
        let before = std::fs::read(w.dir.join("grant.json")).unwrap();
        let agent = signer(&w, &OTHER);
        let o = passkeys(&w, &[("CAKE_SE_SIGNER", &agent), ("CAKE_TEST_ROOT_SPKI", &root)], &["grant"]);
        assert!(!o.status.success());
        let cancel = script(&w, "cancel-signer", "cat > /dev/null; exit 2");
        let o = passkeys(&w, &[("CAKE_SE_SIGNER", &cancel), ("CAKE_TEST_ROOT_SPKI", &root)], &["grant"]);
        assert!(!o.status.success());
        assert!(String::from_utf8_lossy(&o.stderr).contains("nothing changed"), "{o:?}");
        let good = signer(&w, &ROOT);
        let o = passkeys(&w, &[("CAKE_SE_SIGNER", &good), ("CAKE_TEST_ROOT_SPKI", &root)], &["grant", "--days", "91"]);
        assert!(!o.status.success());
        assert_eq!(std::fs::read(w.dir.join("grant.json")).unwrap(), before);
    }
}
