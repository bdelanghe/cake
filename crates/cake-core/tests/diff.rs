//! Units carry the file's real path, whatever git does to it in the `diff --git` header: a path
//! with a space and ` b/` in it, and a path git C-quotes (non-ASCII, a tab, a quote).

use std::path::Path;
use std::process::Command;

fn git(d: &Path, a: &[&str]) {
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
}

#[test]
fn a_unit_path_survives_spaces_and_git_quoting() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    git(p, &["init", "-q", "-b", "main"]);
    git(p, &["config", "user.email", "t@t"]);
    git(p, &["config", "user.name", "t"]);
    git(p, &["config", "core.quotePath", "true"]);
    git(p, &["config", "diff.renames", "true"]);
    let paths = [
        "a b/c.txt",
        "café.txt",
        "tab\there.txt",
        "say \"hi\".txt",
        "plain.txt",
    ];
    for f in paths {
        if let Some(dir) = Path::new(f).parent() {
            std::fs::create_dir_all(p.join(dir)).unwrap();
        }
        std::fs::write(p.join(f), "one\n").unwrap();
    }
    std::fs::write(p.join("old name.txt"), "a\nb\nc\nd\n").unwrap();
    git(p, &["add", "-A"]);
    git(p, &["commit", "-qm", "base"]);
    for f in paths {
        std::fs::write(p.join(f), "one\ntwo\n").unwrap();
    }
    // and a rename to a name with ` b/` in it
    std::fs::create_dir_all(p.join("new b")).unwrap();
    git(p, &["mv", "old name.txt", "new b/name.txt"]);
    git(p, &["commit", "-qam", "wip"]);
    let us = cake_core::tree::units(p, "HEAD~1", "HEAD").unwrap();
    let mut got: Vec<&str> = us.iter().map(|u| u.path.as_str()).collect();
    got.sort();
    let mut want = paths.to_vec();
    want.push("new b/name.txt");
    want.sort();
    assert_eq!(got, want);
}
