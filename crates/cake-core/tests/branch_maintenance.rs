use std::{collections::BTreeSet, fs, path::Path, process::Command};

use cake_core::{absorb, tidy};

fn git(path: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.name=Owner",
            "-c",
            "user.email=owner@example.test",
        ])
        .args(args)
        .current_dir(path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().into()
}

fn fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-b", "main"]);
    fs::write(dir.path().join("same"), "same").unwrap();
    git(dir.path(), &["add", "same"]);
    git(dir.path(), &["commit", "-m", "base"]);
    git(dir.path(), &["branch", "wip/owner"]);
    dir
}

#[test]
fn absorb_reports_every_source_and_leases_one_commit() {
    let dir = fixture();
    let path = dir.path();
    let dest = tempfile::tempdir().unwrap();
    let base = git(path, &["rev-parse", "HEAD"]);
    git(
        path,
        &["clone", "--bare", ".", dest.path().to_str().unwrap()],
    );
    git(path, &["switch", "-c", "source"]);
    fs::create_dir(path.join("nested")).unwrap();
    fs::write(path.join("nested/wanted"), "wanted").unwrap();
    fs::write(path.join("unwanted"), "unwanted").unwrap();
    git(path, &["add", "."]);
    git(path, &["commit", "-m", "source"]);
    git(path, &["config", "user.name", "Owner"]);
    git(path, &["config", "user.email", "owner@example.test"]);
    let text = format!(
        r#"
batter = 'refs/heads/wip/owner'
expected_base = '{base}'
skip = [{{ ref = 'refs/heads/ignore', reason = 'out of scope' }}]
[[sources]]
ref = 'refs/heads/source'
paths = ['nested/wanted']
[[sources]]
ref = 'refs/heads/main'
paths = ['same']
"#
    );
    let repo = gix::open(path).unwrap();
    let remote = gix::open(dest.path()).unwrap();
    let dry = absorb::run(&repo, toml::from_str(&text).unwrap(), Some(&remote), false).unwrap();
    assert_eq!(
        dry.sources
            .iter()
            .map(|row| row.1.as_str())
            .collect::<Vec<_>>(),
        ["skipped (out of scope)", "carried", "already-in-batter"]
    );
    assert_eq!(git(path, &["rev-parse", "wip/owner"]), base);
    assert!(!repo.has_object(dry.tree.parse::<gix::ObjectId>().unwrap()));
    let apply = absorb::run(&repo, toml::from_str(&text).unwrap(), Some(&remote), true).unwrap();
    assert_eq!(apply.tree, dry.tree);
    assert_eq!(git(path, &["rev-parse", "wip/owner^"]), base);
    assert_eq!(
        git(path, &["diff", "--name-only", &base, "wip/owner"]),
        "nested/wanted"
    );
    assert_eq!(
        git(dest.path(), &["rev-parse", "wip/owner"]),
        apply.commit.unwrap()
    );
    assert!(absorb::run(&repo, toml::from_str(&text).unwrap(), None, true).is_err());
}

#[test]
fn tidy_keeps_open_and_checked_out_branches_and_checks_backup() {
    let dir = fixture();
    let path = dir.path();
    let extra = tempfile::tempdir().unwrap();
    let linked = extra.path().join("linked");
    let bundle = extra.path().join("backup.bundle");
    for name in ["ancestor", "open", "checked-out"] {
        git(path, &["branch", name]);
    }
    git(
        path,
        &["worktree", "add", linked.to_str().unwrap(), "checked-out"],
    );
    git(path, &["switch", "-c", "bundled"]);
    git(path, &["commit", "--allow-empty", "-m", "bundle tip"]);
    git(
        path,
        &["bundle", "create", bundle.to_str().unwrap(), "bundled"],
    );
    git(path, &["switch", "-c", "unbundled"]);
    git(path, &["commit", "--allow-empty", "-m", "unbundled tip"]);
    git(path, &["switch", "main"]);

    let repo = gix::open(path).unwrap();
    let proof = tidy::Proof::new(&repo, "refs/heads/wip/owner", Some(&bundle)).unwrap();
    let rows = tidy::local(
        &repo,
        &proof,
        "owner@example.test",
        "wip/owner",
        &BTreeSet::from(["open".into()]),
        false,
    )
    .unwrap();
    let row = |name| rows.iter().find(|row| row.name == name).unwrap();
    assert!(row("ancestor").eligible);
    assert!(row("bundled").eligible);
    assert!(!row("unbundled").eligible);
    assert_eq!(row("checked-out").reason, "checked out in a worktree");
    assert_eq!(row("open").reason, "open pull request");
    assert_eq!(git(path, &["branch", "--list", "ancestor"]), "ancestor");

    let applied = tidy::local(
        &repo,
        &proof,
        "owner@example.test",
        "wip/owner",
        &BTreeSet::from(["open".into()]),
        true,
    )
    .unwrap();
    assert_eq!(applied.iter().filter(|branch| branch.eligible).count(), 2);
    assert_eq!(git(path, &["branch", "--list", "ancestor", "bundled"]), "");
    assert_eq!(git(path, &["branch", "--list", "open"]), "open");

    let mut corrupt = fs::read(&bundle).unwrap();
    *corrupt.last_mut().unwrap() ^= 1;
    fs::write(&bundle, corrupt).unwrap();
    assert!(tidy::Proof::new(&repo, "refs/heads/wip/owner", Some(&bundle)).is_err());
}
