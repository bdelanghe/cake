//! `cake land` holds a head to the checks the trunk's rules require (issue #70), end to end and
//! offline: a stand-in gh with one open, pinned PR whose only check run, `test`, is green.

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

/// A plan of one pinned slice (`cake/one`); GitHub has its PR #2 open on main, its head's one
/// check run (`test`) green, and main's rules requiring the checks `required`.
fn world(required: &[&str]) -> World {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path().to_path_buf();
    std::fs::write(
        dir.join("plan.toml"),
        "[meta]\nbase='main'\n[[slice]]\nid='one'\ntitle='one'\ntake=['a.txt']\n[fridge]\ntake=[]\n",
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
    let rules = if required.is_empty() {
        serde_json::json!([])
    } else {
        serde_json::json!([{
            "type": "required_status_checks",
            "parameters": { "required_status_checks":
                required.iter().map(|c| serde_json::json!({ "context": c })).collect::<Vec<_>>() },
        }])
    };
    std::fs::write(dir.join("rules.json"), rules.to_string()).unwrap();
    let (gh, log) = (dir.join("gh"), dir.join("gh.log"));
    std::fs::write(
        &gh,
        format!(
            "#!/bin/sh\necho \"$*\" >> '{log}'\ncat > /dev/null\nok() {{ printf 'HTTP/2.0 200 OK\\n\\n'; }}\ncase \"$*\" in\n\
             *'-X PUT'*merge-async*) printf 'HTTP/2.0 202 Accepted\\n\\n{{\"status\":\"pending\",\"details\":{{\"uuid\":\"u1\"}}}}' ;;\n\
             *merge-async/u1*) ok; printf '{{\"status\":\"merged\",\"details\":{{\"message\":\"merged\"}}}}' ;;\n\
             *check-runs*) ok; cat '{d}/checks.json' ;;\n\
             *rules/branches/main*) ok; cat '{d}/rules.json' ;;\n\
             *stacks*) ok; printf '[]' ;;\n\
             *'pulls?head='*) ok; cat '{d}/pulls.json' ;;\n\
             *pulls/2*) ok; cat '{d}/pr.json' ;;\n\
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

fn land(w: &World) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_cake"))
        .current_dir(&w.dir)
        // never the host's state folder: a landing asks for fresh shop snapshots there
        .env("XDG_STATE_HOME", w.dir.join("xdg-state"))
        .env("CAKE_GH", &w.gh)
        .args(["land", "--plan", "plan.toml", "--pins", "cake.pins"])
        .args(["--github", "gh", "--github-repo", "o/r", "--apply"])
        .arg("--state")
        .arg(w.dir.join("state"))
        .output()
        .unwrap()
}

fn merges(w: &World) -> usize {
    std::fs::read_to_string(&w.log)
        .unwrap_or_default()
        .lines()
        .filter(|l| l.contains("-X PUT"))
        .count()
}

#[test]
fn a_green_head_lands_when_every_required_check_has_run() {
    for required in [&[][..], &["test"][..]] {
        let w = world(required);
        let o = land(&w);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        assert_eq!(merges(&w), 1, "{required:?}");
    }
}

/// `test` is green and is the head's only run; main also requires `Claude Approvals`, which has
/// not started. Nothing is ready, and no merge is sent.
#[test]
fn a_required_check_that_has_not_reported_holds_the_landing() {
    let w = world(&["test", "Claude Approvals"]);
    let o = land(&w);
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(
        out.contains("wait one (#2): a required check has not reported on its head: Claude Approvals"),
        "{out}{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(out.contains("nothing is ready to land"), "{out}");
    assert_eq!(merges(&w), 0, "a merge was sent past a required check");
}

/// Rules that cannot be read land nothing (here the reply to the rules GET is not a list).
#[test]
fn unreadable_rules_land_nothing() {
    let w = world(&[]);
    std::fs::remove_file(w.dir.join("rules.json")).unwrap();
    let o = land(&w);
    assert!(!o.status.success());
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("rules/branches/main"),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert_eq!(merges(&w), 0);
}
