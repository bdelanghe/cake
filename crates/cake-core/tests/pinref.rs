use std::path::Path;
use std::process::Command;

use cake_core::pinref::{keep, name, on_remote};

fn git(d: &Path, a: &[&str]) -> String {
    let o = Command::new("git").arg("-C").arg(d).args(a).output().unwrap();
    assert!(o.status.success(), "{a:?}: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

/// A bare origin and a clone of it on `wip`, whose one commit holds a `.qual` record `r1`.
fn world() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf, String) {
    let d = tempfile::tempdir().unwrap();
    let origin = d.path().join("origin.git");
    let work = d.path().join("work");
    git(d.path(), &["init", "-q", "--bare", origin.to_str().unwrap()]);
    git(d.path(), &["init", "-q", "-b", "wip", work.to_str().unwrap()]);
    git(&work, &["config", "user.email", "t@t"]);
    git(&work, &["config", "user.name", "t"]);
    git(&work, &["remote", "add", "origin", origin.to_str().unwrap()]);
    std::fs::write(work.join(".qual"), "{\"id\":\"r1\",\"subject\":\"pay.table\"}\n").unwrap();
    git(&work, &["add", "-A"]);
    git(&work, &["commit", "-qm", "r1"]);
    git(&work, &["push", "-q", "origin", "wip"]);
    let sha = git(&work, &["rev-parse", "HEAD"]);
    (d, origin, work, sha)
}

/// The commit a derivation was cut from stays readable after the wip is rewritten past it and
/// origin collects its garbage: the pin ref keeps it, and a fresh clone fetches it by that ref.
#[test]
fn a_pinned_commit_survives_a_rewritten_wip_and_is_fetched_by_its_pin_ref() {
    let (d, origin, work, sha) = world();
    assert_eq!(keep(&work, "origin", &sha).unwrap(), name(&sha));
    // again: already kept, nothing moves
    assert_eq!(keep(&work, "origin", &sha).unwrap(), name(&sha));
    assert_eq!(on_remote(&work, "origin", &sha).unwrap().as_deref(), Some(sha.as_str()));
    // the wip is rewritten: the pinned commit is on no branch any more
    git(&work, &["checkout", "-q", "--orphan", "fresh"]);
    std::fs::write(work.join(".qual"), "{\"id\":\"r2\"}\n").unwrap();
    git(&work, &["add", "-A"]);
    git(&work, &["commit", "-qm", "rewritten"]);
    git(&work, &["push", "-q", "-f", "origin", "fresh:wip"]);
    git(&origin, &["reflog", "expire", "--expire=now", "--all"]);
    git(&origin, &["gc", "-q", "--prune=now"]);
    assert!(!git(&origin, &["branch", "--contains", &sha]).contains("wip"));
    // a fresh clone reads the record at the pinned commit through the pin ref
    let fresh = d.path().join("fresh");
    git(d.path(), &["init", "-q", fresh.to_str().unwrap()]);
    git(&fresh, &["fetch", "-q", origin.to_str().unwrap(), &format!("{}:{}", name(&sha), name(&sha))]);
    let text = git(&fresh, &["show", &format!("{sha}:.qual")]);
    assert!(text.contains("\"r1\""), "{text}");
}

#[test]
fn a_pin_origin_will_not_take_is_refused_saying_why() {
    let (_d, origin, work, sha) = world();
    let hook = origin.join("hooks/pre-receive");
    std::fs::write(&hook, "#!/bin/sh\necho 'no custom refs here' >&2\nexit 1\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let e = format!("{:#}", keep(&work, "origin", &sha).unwrap_err());
    assert!(e.contains(&name(&sha)) && e.contains("did not take the pin ref"), "{e}");
    assert!(e.contains("no custom refs here"), "{e}");
}

#[test]
fn only_a_full_commit_id_this_repository_holds_is_pinned() {
    let (_d, _origin, work, sha) = world();
    let e = keep(&work, "origin", &sha[..12]).unwrap_err().to_string();
    assert!(e.contains("not a full commit id"), "{e}");
    let e = keep(&work, "origin", &"0".repeat(40)).unwrap_err().to_string();
    assert!(e.contains("no such commit"), "{e}");
}
