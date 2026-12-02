//! `cake land`'s gates on the repository, end to end and offline: a stand-in gh that holds one
//! open, pinned, green PR and merges whatever it is asked to, logging every call.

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
    let (gh, log) = (dir.join("gh"), dir.join("gh.log"));
    std::fs::write(
        &gh,
        format!(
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
    Command::new(env!("CARGO_BIN_EXE_cake"))
        .current_dir(&w.dir)
        .env("CAKE_GH", &w.gh)
        .args(["land", "--plan", "plan.toml", "--pins", "cake.pins"])
        .args(["--github", "gh", "--github-repo", repo, "--apply"])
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

/// The harness itself: on a repository no gate covers, the green pinned PR lands.
#[test]
fn a_green_pinned_pr_lands_where_no_gate_applies() {
    let w = world();
    let o = land(&w, "o/r");
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(merges(&w), 1);
}

/// GitHub names a repository without regard to case, so `Empathic/Toolpath` is empathic's: no
/// merge without Bobby's `--merge-approval`, as for `empathic/toolpath`.
#[test]
fn empathic_needs_the_merge_approval_however_the_owner_is_cased() {
    for repo in ["empathic/toolpath", "Empathic/toolpath", "EMPATHIC/Toolpath"] {
        let w = world();
        let o = land(&w, repo);
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(!o.status.success(), "{repo} landed without an approval");
        assert!(err.contains("--merge-approval"), "{repo}: {err}");
        assert_eq!(merges(&w), 0, "{repo}: a merge was sent");
    }
}

/// The approvers policy covers `bdelanghe/home`; a run that cannot be classified there lands
/// nothing (this gh has no compare to classify from). The same repository under another casing
/// is still that repository.
#[test]
fn a_classified_repo_is_classified_however_its_name_is_cased() {
    for repo in ["bdelanghe/home", "BDelanghe/Home"] {
        let w = world();
        let o = land(&w, repo);
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(!o.status.success(), "{repo} landed unclassified");
        assert!(err.contains("cannot classify the run"), "{repo}: {err}");
        assert_eq!(merges(&w), 0, "{repo}: a merge was sent");
    }
}

/// A `--github-repo` that is not `owner/name` is refused before GitHub is read.
#[test]
fn a_repo_that_is_not_owner_name_is_refused() {
    for repo in ["empathic", "o/r/../../empathic/toolpath", "o/r.git", "o/"] {
        let w = world();
        let o = land(&w, repo);
        assert!(!o.status.success(), "{repo}");
        assert!(
            String::from_utf8_lossy(&o.stderr).contains("not a GitHub repository"),
            "{repo}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        assert!(!w.log.exists(), "{repo}: GitHub was read");
    }
}
