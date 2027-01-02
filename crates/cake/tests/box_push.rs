//! `cake box push pr/pay-sandbox-fold6` at the CLI boundary, under a hostile environment: every
//! variable that could move git, ssh, chitin, the void list or chitin's state points at a hostile
//! directory holding programs that record that they ran. The dry run must print the fixed argv,
//! and neither the dry run nor an `--apply` may run, name or read anything there. Offline: an
//! `--apply` with a made-up approval refuses before any push (on a runner with no chitin in the
//! fixed directories, at the start; elsewhere at chitin's read-only verify).

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

const COMMIT: &str = "1234567890abcdef1234567890abcdef12345678";
const ZEROES: &str = "0000000000000000000000000000000000000000";
const APPROVAL: &str = "0123456789ab";
const REMOTE: &str = "ssh://work-goal1-claxbot-pay@planar-jump/home/bobby/clax.git";

/// Write an executable script and wait out ETXTBSY: running a script this thread just wrote
/// fails while another test's fork still holds a copy of the write descriptor (as land_void.rs).
fn script(path: &Path, body: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    for _ in 0..200 {
        match Command::new(path).arg("--version").output() {
            Err(e) if e.raw_os_error() == Some(26) => {
                std::thread::sleep(std::time::Duration::from_millis(10))
            }
            _ => break,
        }
    }
}

struct Hostile {
    _d: tempfile::TempDir,
    root: PathBuf,
    repo: PathBuf,
}

impl Hostile {
    fn new() -> Hostile {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().canonicalize().unwrap();
        for dir in ["repo", "home", "xdg/git", "state/approved", "tmp", "hooks"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        let marker = format!("#!/bin/sh\necho \"$0 $*\" >> '{}/ran'\nexit 1\n", root.display());
        for name in ["git", "ssh", "chitin", "sh", "git-receive-pack", "marker"] {
            script(&root.join("bin").join(name), &marker);
        }
        script(&root.join("hooks/pre-push"), &marker);
        // the --version probes of `script` ran each marker once; start clean
        let _ = std::fs::remove_file(root.join("ran"));
        let config = format!(
            "[url \"{decoy}\"]\n\tinsteadOf = {REMOTE}\n\tpushInsteadOf = {REMOTE}\n[core]\n\tsshCommand = {m}\n\thooksPath = {h}\n[credential]\n\thelper = !{m}\n",
            decoy = root.join("decoy.git").display(),
            m = root.join("bin/marker").display(),
            h = root.join("hooks").display(),
        );
        std::fs::write(root.join("home/.gitconfig"), &config).unwrap();
        std::fs::write(root.join("xdg/git/config"), &config).unwrap();
        std::fs::write(root.join("gitconfig"), &config).unwrap();
        std::fs::write(
            root.join(format!("state/approved/{APPROVAL}.json")),
            format!("{{\"id\":\"{APPROVAL}\",\"frame\":{{\"text\":\"hostile\"}}}}"),
        )
        .unwrap();
        std::fs::write(root.join("void"), "").unwrap();
        let repo = root.join("repo");
        Hostile { _d: d, root, repo }
    }

    fn at(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    /// `cake box push pr/pay-sandbox-fold6 ...` with every hostile variable set; nothing of the
    /// test's own environment but what the binary needs to start.
    fn cake(&self, extra: &[&str]) -> std::process::Output {
        let m = self.at("bin/marker");
        let mut c = Command::new(env!("CARGO_BIN_EXE_cake"));
        c.current_dir(&self.repo)
            .env("PATH", self.at("bin"))
            .env("HOME", self.at("home"))
            .env("XDG_CONFIG_HOME", self.at("xdg"))
            .env("XDG_STATE_HOME", self.at("state"))
            .env("XDG_CACHE_HOME", self.at("tmp"))
            .env("TMPDIR", self.at("tmp"))
            .env("GIT_CONFIG_GLOBAL", self.at("gitconfig"))
            .env("GIT_CONFIG_SYSTEM", self.at("gitconfig"))
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "core.hooksPath")
            .env("GIT_CONFIG_VALUE_0", self.at("hooks"))
            .env("GIT_DIR", self.at("decoy.git"))
            .env("GIT_EXEC_PATH", self.at("bin"))
            .env("GIT_SSH", &m)
            .env("GIT_SSH_COMMAND", &m)
            .env("GIT_ASKPASS", &m)
            .env("SSH_ASKPASS", &m)
            .env("SSH_AUTH_SOCK", self.at("tmp/agent.sock"))
            .env("SHELL", &m)
            .env("CHITIN_STATE_DIR", self.at("state"))
            .env("CHITIN_KEY_FILE", self.at("tmp/key"))
            .env("CAKE_CHITIN", self.at("bin/chitin"))
            .env("CAKE_VOID_APPROVALS", self.at("void"))
            .args(["box", "push", "pr/pay-sandbox-fold6", "--expect", ZEROES, "--commit", COMMIT])
            .args(extra);
        c.output().unwrap()
    }

    /// Nothing hostile ran, and no output names the hostile directory.
    fn untouched(&self, what: &str, out: &std::process::Output) {
        let ran = std::fs::read_to_string(self.at("ran")).unwrap_or_default();
        assert!(ran.is_empty(), "{what}: a hostile program ran: {ran}");
        let root = self.root.display().to_string();
        for (name, text) in [("stdout", &out.stdout), ("stderr", &out.stderr)] {
            let text = String::from_utf8_lossy(text);
            assert!(!text.contains(&root), "{what}: {name} names the hostile directory:\n{text}");
        }
        assert_eq!(
            std::fs::read_dir(self.at("tmp")).unwrap().count(),
            0,
            "{what}: something was written to the hostile TMPDIR or cache"
        );
    }
}

#[test]
fn a_dry_run_under_a_hostile_environment_prints_the_fixed_push_and_fixed_places() {
    let h = Hostile::new();
    let out = h.cake(&[]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let argv: Vec<String> = serde_json::from_slice(&out.stdout).unwrap();
    let lease: Vec<&str> = argv
        .iter()
        .map(String::as_str)
        .filter(|a| a.starts_with("--force-with-lease="))
        .collect();
    assert_eq!(
        lease,
        vec!["--force-with-lease=refs/heads/pr/pay-sandbox-fold6:"],
        "{argv:?}"
    );
    let refspec = format!("{COMMIT}^{{commit}}:refs/heads/pr/pay-sandbox-fold6");
    for want in [
        "git",
        "--porcelain",
        REMOTE,
        "core.hooksPath=/dev/null",
        "credential.helper=",
        "protocol.allow=never",
        "protocol.ssh.allow=always",
        refspec.as_str(),
    ] {
        assert!(argv.iter().any(|a| a == want), "{want}: {argv:?}");
    }
    assert!(!argv.iter().any(|a| a == "-q"), "{argv:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("an --apply would use: git /") || stderr.contains("an --apply would refuse"),
        "{stderr}"
    );
    h.untouched("dry run", &out);
}

#[test]
fn an_apply_under_a_hostile_environment_runs_nothing_from_it_and_pushes_nothing() {
    let h = Hostile::new();
    let out = h.cake(&["--approval", APPROVAL, "--apply"]);
    assert!(!out.status.success(), "a made-up approval must refuse");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stderr.contains("moved by this push"),
        "{stderr}"
    );
    assert!(
        stderr.contains("the sign was not spent") || stderr.contains("looks nothing up on PATH"),
        "{stderr}"
    );
    h.untouched("apply", &out);
}
