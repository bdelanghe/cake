//! The void list takes an approval back (`CAKE_VOID_APPROVALS`). End to end and offline: a
//! stand-in gh with one open, pinned, green PR, a stand-in chitin holding Bobby's verified
//! signed-commits ruling for `o/r`, and `cake land --signatures-ruling <id> --apply`.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

const HEAD: &str = "74690c01725c883ac694a767833d33aa53f230d4";
const RULING: &str = "257512d8-2fb3-48a5-832e-f5ce751ce04c";

struct World {
    _d: tempfile::TempDir,
    dir: PathBuf,
    gh: PathBuf,
    chitin: PathBuf,
    log: PathBuf,
}

fn golden(name: &str) -> serde_json::Value {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../cake-gh/tests/golden/github/cake")
        .join(name);
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}

/// Write an executable script and wait out ETXTBSY: running a script this thread just wrote
/// fails while another test's fork still holds a copy of the write descriptor (as accept.rs does).
fn script(path: &Path, body: &str) {
    std::fs::write(path, body).unwrap();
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

fn world() -> World {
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
    std::fs::write(dir.join("pulls.json"), format!("[{pr}]")).unwrap();
    std::fs::write(dir.join("pr.json"), pr.to_string()).unwrap();
    std::fs::write(
        dir.join("checks.json"),
        golden("check-runs-74690c0.json").to_string(),
    )
    .unwrap();
    let (gh, log) = (dir.join("gh"), dir.join("gh.log"));
    script(
        &gh,
        &format!(
            "#!/bin/sh\necho \"$*\" >> '{log}'\ncat > /dev/null\nok() {{ printf 'HTTP/2.0 200 OK\\n\\n'; }}\ncase \"$*\" in\n\
             *'-X PUT'*merge-async*) printf 'HTTP/2.0 202 Accepted\\n\\n{{\"status\":\"pending\",\"details\":{{\"uuid\":\"u1\"}}}}' ;;\n\
             *merge-async/u1*) ok; printf '{{\"status\":\"merged\",\"details\":{{\"message\":\"merged\"}}}}' ;;\n\
             *check-runs*) ok; cat '{d}/checks.json' ;;\n\
             *rules/branches/*) ok; printf '[]' ;;\n\
             *stacks*) ok; printf '[]' ;;\n\
             *'pulls?head='*) ok; cat '{d}/pulls.json' ;;\n\
             *pulls/2*) ok; cat '{d}/pr.json' ;;\n\
             *) printf 'HTTP/2.0 404 Not Found\\n\\n{{\"message\":\"Not Found\"}}' ;;\n\
             esac\n",
            log = log.display(),
            d = dir.display()
        ),
    );
    let _ = std::fs::remove_file(&log);
    // chitin: Bobby's ruling in an inbox, and a flow log that received it verified by his key
    std::fs::create_dir_all(dir.join("chitin-state/inbox")).unwrap();
    let m = serde_json::json!({"ts": "2026-10-29T15:45:32.342Z", "msg_id": RULING, "from": "bobby", "to": "cake",
        "text": "Ruling (Bobby): cake may land with bypass_rules on o/r for required-signed-commits only"});
    std::fs::write(dir.join("chitin-state/inbox/cake.jsonl"), format!("{m}\n")).unwrap();
    let row = serde_json::json!({"side": "received", "op": "say", "msg_id": RULING, "from": "bobby", "outcome": "written", "verified": "key"});
    let chitin = dir.join("chitin");
    script(&chitin, &format!("#!/bin/sh\necho '{row}'\n"));
    World {
        _d: d,
        dir,
        gh,
        chitin,
        log,
    }
}

/// `cake land --signatures-ruling <the ruling> --apply`, with `void` as the void list's path.
fn land(w: &World, void: &Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_cake"))
        .current_dir(&w.dir)
        // never the host's state folder: a landing asks for fresh shop snapshots there
        .env("XDG_STATE_HOME", w.dir.join("xdg-state"))
        .env("CAKE_GH", &w.gh)
        .env("CAKE_CHITIN", &w.chitin)
        .env("CHITIN_STATE_DIR", w.dir.join("chitin-state"))
        .env("CAKE_VOID_APPROVALS", void)
        .args(["land", "--plan", "plan.toml", "--pins", "cake.pins"])
        .args(["--github", "gh", "--github-repo", "o/r", "--apply"])
        .args(["--signatures-ruling", &RULING[..8]])
        .arg("--state")
        .arg(w.dir.join("state"))
        .output()
        .unwrap()
}

fn merges(w: &World) -> Vec<String> {
    std::fs::read_to_string(&w.log)
        .unwrap_or_default()
        .lines()
        .filter(|l| l.contains("-X PUT"))
        .map(String::from)
        .collect()
}

/// The harness: a ruling that is not void lands the PR with the rules bypassed; once the list
/// names it, nothing lands.
#[test]
fn a_ruling_lands_until_the_void_list_names_it() {
    let w = world();
    let void = w.dir.join("VOID_APPROVALS");
    std::fs::write(&void, "# nothing void yet\n").unwrap();
    let o = land(&w, &void);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(merges(&w).len(), 1);

    let w = world();
    let void = w.dir.join("VOID_APPROVALS");
    std::fs::write(&void, format!("{}  # given by mistake\n", &RULING[..8])).unwrap();
    let o = land(&w, &void);
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("is void"));
    assert!(merges(&w).is_empty());
}

/// The list names the ruling, but one byte of a comment is not UTF-8 (a pasted Latin-1
/// character). The list cannot be checked, so no approval is taken: nothing lands.
#[test]
fn a_void_list_that_is_not_utf8_voids_everything_not_nothing() {
    let w = world();
    let void = w.dir.join("VOID_APPROVALS");
    let mut bytes = format!("{}  # approuv", &RULING[..8]).into_bytes();
    bytes.extend(b"\xe9 par erreur\n");
    std::fs::write(&void, bytes).unwrap();
    let o = land(&w, &void);
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(!o.status.success(), "a voided ruling landed: {:?}", merges(&w));
    assert!(err.contains("not UTF-8"), "{err}");
    assert!(merges(&w).is_empty());
}

/// A void list that is named but is not a readable file (a directory, a mistyped path) is not
/// "nothing is void".
#[test]
fn a_void_list_that_cannot_be_read_lands_nothing() {
    for void in ["a-directory", "no-such-file"] {
        let w = world();
        std::fs::create_dir_all(w.dir.join("a-directory")).unwrap();
        let o = land(&w, &w.dir.join(void));
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(!o.status.success(), "{void}: landed: {:?}", merges(&w));
        assert!(err.contains("cannot be read"), "{void}: {err}");
        assert!(merges(&w).is_empty(), "{void}");
    }
}

/// A plan landing in a repository whose own configuration names a program (here
/// `core.sshCommand`) refuses before git runs there and before any GitHub request: the check
/// comes first, ahead of reading the plan and the restack fetch.
#[test]
fn a_plan_landing_in_a_repository_whose_configuration_runs_a_program_refuses_first() {
    let w = world();
    let git = |a: &[&str]| {
        let o = Command::new("git")
            .current_dir(&w.dir)
            .args(a)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(o.status.success(), "git {a:?}: {}", String::from_utf8_lossy(&o.stderr));
    };
    git(&["init", "-q"]);
    let marker = w.dir.join("ran");
    git(&["config", "core.sshCommand", &format!("touch {}", marker.display())]);
    let void = w.dir.join("void");
    std::fs::write(&void, "").unwrap();
    let o = land(&w, &void);
    let err = String::from_utf8_lossy(&o.stderr).to_lowercase();
    assert!(!o.status.success(), "{err}");
    assert!(err.contains("core.sshcommand"), "{err}");
    assert!(!marker.exists());
    assert!(!w.log.exists(), "a GitHub request was made before the refusal");
    assert!(merges(&w).is_empty());
}

/// F3b, every verb: each plan and signature verb that runs git in the caller's repository
/// (`CALLER_REPO_FIRST` in main.rs, a derived plan's read through `ice` and `slice`, and `cake
/// land` of a plan above) refuses a repository whose own configuration names a program before
/// any git runs there. The program is an fsmonitor (which an index-reading git would start) and
/// an ssh command; the marker it would write never appears, and the refusal names the key.
#[test]
fn every_plan_and_signature_verb_checks_the_repository_configuration_before_git_runs() {
    let verbs: &[&[&str]] = &[
        &["plan"],
        &["verify-signed", HEAD],
        &["apply", "--base", "main", "--when", "0"],
        // no --plan and no plan file: the plan is derived from the repository with git
        &["ice"],
        &["slice"],
        // a plan file named: the configuration is checked before the plan is read
        &["ice", "--plan", "cut.toml"],
        &["slice", "--plan", "cut.toml"],
    ];
    for verb in verbs {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path();
        let git = |a: &[&str]| {
            let o = Command::new("git")
                .current_dir(dir)
                .args(a)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output()
                .unwrap();
            assert!(o.status.success(), "git {a:?}: {}", String::from_utf8_lossy(&o.stderr));
        };
        git(&["init", "-q"]);
        let marker = dir.join("ran");
        let program = dir.join("program");
        script(&program, &format!("#!/bin/sh\ntouch '{}'\n", marker.display()));
        // written straight into the configuration: no git runs in the repository once it names
        // the program, so only cake could start it
        let config = dir.join(".git").join("config");
        let mut text = std::fs::read_to_string(&config).unwrap();
        text.push_str(&format!(
            "[core]\n\tfsmonitor = {p}\n\tsshCommand = {p}\n",
            p = program.display()
        ));
        std::fs::write(&config, text).unwrap();
        // `script` runs the program once itself (it waits out a busy text file), so its marker is
        // cleared here, after the last run that is not cake's
        let _ = std::fs::remove_file(&marker);
        assert!(!marker.exists(), "{verb:?}: the program ran before cake did");
        let o = Command::new(env!("CARGO_BIN_EXE_cake"))
            .current_dir(dir)
            .env("XDG_STATE_HOME", dir.join("xdg-state"))
            .args(*verb)
            .args(["--repo", "."])
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&o.stderr).to_lowercase();
        assert!(!o.status.success(), "{verb:?}: {err}");
        assert!(err.contains("core.fsmonitor"), "{verb:?} did not refuse on the configuration first: {err}");
        assert!(!marker.exists(), "{verb:?} ran a program the repository named");
    }
}
