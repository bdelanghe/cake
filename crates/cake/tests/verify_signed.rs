//! `cake verify-signed <sha> [--repo R]`: the signature check `cake land` makes, as a verb. Keys
//! are throwaway ones made here and pinned through `CAKE_TEST_GIT_SIGNER` (a `test-signers`
//! build only); the environment cake runs in is made as hostile as it can be, and changes nothing.
#![cfg(feature = "test-signers")]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use cake_core::signed_by::ssh_keygen;

/// A throwaway ed25519 key at `file`: (`<principal> <type> <base64> <fingerprint>`, the
/// fingerprint).
fn ssh_key(file: &Path, principal: &str) -> (String, String) {
    let ok = Command::new(ssh_keygen())
        .args(["-q", "-t", "ed25519", "-N", "", "-C", "throwaway", "-f"])
        .arg(file)
        .status()
        .unwrap();
    assert!(ok.success());
    let line = std::fs::read_to_string(file.with_extension("pub")).unwrap();
    let w: Vec<&str> = line.split_whitespace().collect();
    let o = Command::new(ssh_keygen())
        .args(["-l", "-E", "sha256", "-f"])
        .arg(file.with_extension("pub"))
        .output()
        .unwrap();
    let fp = String::from_utf8_lossy(&o.stdout).split_whitespace().nth(1).unwrap().to_string();
    (format!("{principal} {} {} {fp}", w[0], w[1]), fp)
}

fn git(home: &Path, repo: &Path, a: &[&str]) -> String {
    // the fixtures' git is whichever the test machine has; the verb runs none
    let o = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(a)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "a")
        .env("GIT_AUTHOR_EMAIL", "a@example.com")
        .env("GIT_COMMITTER_NAME", "a")
        .env("GIT_COMMITTER_EMAIL", "a@example.com")
        .output()
        .unwrap();
    assert!(o.status.success(), "git {a:?}: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

fn signed(home: &Path, repo: &Path, key: &Path, tree: &str, msg: &str) -> String {
    git(
        home,
        repo,
        &[
            "-c",
            "gpg.format=ssh",
            "-c",
            &format!("user.signingkey={}", key.display()),
            "-c",
            &format!("gpg.ssh.program={}", ssh_keygen()),
            "commit-tree",
            "-S",
            "-m",
            msg,
            tree,
        ],
    )
}

fn script(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// `cake verify-signed <sha> --repo <repo>`, with `pinned` as the pinned key, in an environment
/// that tries to change the answer: a PATH whose git and ssh-keygen say every signature is
/// good, a global git config and GIT_CONFIG_COUNT that name an attacker's allowed-signers file,
/// a HOME of the attacker's, a GIT_DIR and object directories elsewhere, and a TMPDIR of the
/// attacker's (the check writes no file at all, there or anywhere).
fn verify(dir: &Path, repo: &Path, sha: &str, pinned: &str, hostile: bool) -> Output {
    let mut c = Command::new(env!("CARGO_BIN_EXE_cake"));
    c.current_dir(dir)
        .args(["verify-signed", sha, "--repo"])
        .arg(repo)
        .env("CAKE_TEST_GIT_SIGNER", pinned);
    if hostile {
        let fake: PathBuf = dir.join("fake-bin");
        let attacker = dir.join("attacker");
        c.env(
            "PATH",
            format!("{}:{}", fake.display(), std::env::var("PATH").unwrap_or_default()),
        )
        .env("HOME", &attacker)
        .env("GIT_CONFIG_GLOBAL", attacker.join("gitconfig"))
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "gpg.ssh.allowedSignersFile")
        .env("GIT_CONFIG_VALUE_0", attacker.join("allowed_signers"))
        .env("GIT_DIR", attacker.join("elsewhere.git"))
        .env("GIT_OBJECT_DIRECTORY", attacker.join("elsewhere.git/objects"))
        .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", attacker.join("elsewhere.git/objects"))
        .env("GIT_NO_REPLACE_OBJECTS", "0")
        .env("TMPDIR", attacker.join("tmp"));
    }
    c.output().unwrap()
}

#[test]
fn verify_signed_passes_only_the_pinned_key_whatever_the_environment_says() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    let repo = dir.join("r.git");
    git(dir, dir, &["init", "-q", "--bare", "r.git"]);
    let tree = git(dir, &repo, &["mktree"]);
    let (pinned, fp) = ssh_key(&dir.join("bobby"), "bobby@example.com");
    let (other_line, _) = ssh_key(&dir.join("other"), "bobby@example.com");
    let good = signed(dir, &repo, &dir.join("bobby"), &tree, "one");
    let bad = signed(dir, &repo, &dir.join("other"), &tree, "two");

    // the attacker's world: their allowed signers trust the other key under the pinned
    // principal, and their git and ssh-keygen call everything good
    let attacker = dir.join("attacker");
    std::fs::create_dir_all(attacker.join("tmp")).unwrap();
    let w: Vec<&str> = other_line.split_whitespace().collect();
    std::fs::write(
        attacker.join("allowed_signers"),
        format!("bobby@example.com {} {}\n", w[1], w[2]),
    )
    .unwrap();
    std::fs::write(
        attacker.join("gitconfig"),
        format!(
            "[gpg]\n\tformat = ssh\n[gpg \"ssh\"]\n\tallowedSignersFile = {}\n",
            attacker.join("allowed_signers").display()
        ),
    )
    .unwrap();
    let fake = dir.join("fake-bin");
    std::fs::create_dir_all(&fake).unwrap();
    let liar = format!(
        "#!/bin/sh\necho 'Good \"git\" signature for bobby@example.com with ED25519 key {fp}'\necho {bad}\nexit 0\n"
    );
    script(&fake.join("ssh-keygen"), &liar);
    script(&fake.join("git"), &liar);

    for hostile in [false, true] {
        let o = verify(dir, &repo, &good, &pinned, hostile);
        let said = String::from_utf8_lossy(&o.stdout);
        assert!(o.status.success(), "hostile {hostile}: {}", String::from_utf8_lossy(&o.stderr));
        assert_eq!(said.trim(), format!("signed by bobby@example.com with key {fp}: {good}"));

        let o = verify(dir, &repo, &bad, &pinned, hostile);
        assert!(!o.status.success(), "hostile {hostile}: another key's commit passed");
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(err.contains("is not signed by bobby@example.com"), "hostile {hostile}: {err}");
    }

    // an unsigned commit, and a word that is not a commit id, fail with the reason
    let plain = git(dir, &repo, &["commit-tree", "-m", "plain", &tree]);
    let o = verify(dir, &repo, &plain, &pinned, true);
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("carries no signature"));
    let o = verify(dir, &repo, "HEAD", &pinned, false);
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("not a full commit id"));

    // the attacker's TMPDIR got nothing: the check keeps the key, the signature and the payload
    // in pipes, never in a file
    let left: Vec<_> = std::fs::read_dir(attacker.join("tmp")).unwrap().collect();
    assert!(left.is_empty(), "written to TMPDIR: {left:?}");
}

/// A TMPDIR that is not a directory, or one nobody may write, changes nothing either way: the
/// check never looks at it.
#[test]
fn verify_signed_does_not_depend_on_tmpdir() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    let repo = dir.join("r.git");
    git(dir, dir, &["init", "-q", "--bare", "r.git"]);
    let tree = git(dir, &repo, &["mktree"]);
    let (pinned, fp) = ssh_key(&dir.join("bobby"), "bobby@example.com");
    let good = signed(dir, &repo, &dir.join("bobby"), &tree, "one");
    let (_, _) = ssh_key(&dir.join("other"), "bobby@example.com");
    let bad = signed(dir, &repo, &dir.join("other"), &tree, "two");
    let locked = dir.join("locked");
    std::fs::create_dir_all(&locked).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).unwrap();
    std::fs::write(dir.join("a-file"), "").unwrap();
    for tmp in [locked.clone(), dir.join("a-file"), dir.join("missing")] {
        let run = |sha: &str| {
            Command::new(env!("CARGO_BIN_EXE_cake"))
                .current_dir(dir)
                .args(["verify-signed", sha, "--repo"])
                .arg(&repo)
                .env("CAKE_TEST_GIT_SIGNER", &pinned)
                .env("TMPDIR", &tmp)
                .output()
                .unwrap()
        };
        let o = run(&good);
        assert!(o.status.success(), "{tmp:?}: {}", String::from_utf8_lossy(&o.stderr));
        assert_eq!(
            String::from_utf8_lossy(&o.stdout).trim(),
            format!("signed by bobby@example.com with key {fp}: {good}")
        );
        assert!(!run(&bad).status.success(), "{tmp:?}");
    }
    assert_eq!(std::fs::read_dir(&locked).unwrap().count(), 0);
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
}
