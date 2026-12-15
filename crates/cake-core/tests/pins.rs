//! A qual a derivation cites is a pinned pair, (record id, full commit id), checked against that
//! commit and never re-resolved.

use std::path::Path;
use std::process::Command;

use cake_core::qual::{Pin, permalink, read, verify_pins};

fn git(d: &Path, a: &[&str]) -> String {
    let o = Command::new("git").arg("-C").arg(d).args(a).output().unwrap();
    assert!(o.status.success(), "{a:?}: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8(o.stdout).unwrap().trim().to_string()
}

fn intent(id: &str) -> String {
    format!(
        r#"{{"metabox":"1","type":"annotation","subject":"a.txt","issuer":"seat:t","created_at":"2026-12-02T00:00:00Z","id":"{id}","body":{{"kind":"intent","summary":"A changes"}}}}"#
    )
}

/// main: a.txt; then the commit that writes record i1; then one that leaves it alone.
fn repo() -> (tempfile::TempDir, String, String) {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    git(p, &["init", "-q", "-b", "main"]);
    git(p, &["config", "user.email", "t@t"]);
    git(p, &["config", "user.name", "t"]);
    std::fs::write(p.join("a.txt"), "a\n").unwrap();
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "base"]);
    let base = git(p, &["rev-parse", "HEAD"]);
    std::fs::write(p.join(".qual"), intent("i1") + "\n").unwrap();
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "intent"]);
    let wrote = git(p, &["rev-parse", "HEAD"]);
    std::fs::write(p.join("a.txt"), "a\nA\n").unwrap();
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "later"]);
    (d, base, wrote)
}

#[test]
fn a_record_is_pinned_to_the_commit_that_wrote_it_and_a_later_commit_leaves_the_pin_alone() {
    let (d, _, wrote) = repo();
    let rs = read(d.path(), "HEAD").unwrap();
    assert_eq!(rs.len(), 1);
    assert_eq!(rs[0].at.as_deref(), Some(wrote.as_str()));
    let pin = Pin { id: "i1".into(), sha: wrote };
    assert!(verify_pins(d.path(), &[pin]).is_ok());
}

#[test]
fn a_pin_with_no_commit_id_is_refused() {
    let (d, _, wrote) = repo();
    for sha in ["", "main", &wrote[..12]] {
        let err = verify_pins(d.path(), &[Pin { id: "i1".into(), sha: sha.into() }])
            .unwrap_err()
            .to_string();
        assert!(err.contains("i1: no commit id"), "{sha:?}: {err}");
    }
}

#[test]
fn a_pin_whose_commit_does_not_hold_the_record_is_refused() {
    let (d, base, _) = repo();
    let err = verify_pins(d.path(), &[Pin { id: "i1".into(), sha: base.clone() }])
        .unwrap_err()
        .to_string();
    assert!(err.contains(&format!("i1@{base}: that commit holds no record i1")), "{err}");
}

#[test]
fn a_pinned_qual_links_to_its_changeling_permalink() {
    let pin = Pin { id: "i1".into(), sha: "a".repeat(40) };
    assert_eq!(
        permalink("https://changeling.example/", "empathic/clax", &pin),
        format!("https://changeling.example/gh/empathic/clax/qual/i1@{}", "a".repeat(40))
    );
}
