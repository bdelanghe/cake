//! The repository's own configuration, held off every git call of the land and restack paths.
//!
//! The pinned git is sealed (`pinned_tools::sealed_git`): no system or global configuration and
//! none of the caller's environment. The repository's own `config` is still read, and it can name
//! programs git runs (a hooks path, an fsmonitor, a merge driver, a textconv, an ssh command, a
//! signing key command) or send a transport elsewhere (`url.*.insteadOf`, `http.*`, `protocol.*`,
//! an `include.path` that brings any of these in). Two parts close that:
//!
//! 1. [`args`]: `-c` options every such call carries, over whatever the repository says (`-c`
//!    wins over the repository's file): no hooks, no fsmonitor, no askpass, no signing key
//!    command, no attributes file, no alternate refs command, no automatic gc or maintenance, the
//!    pinned ssh, and only the transports the call needs (https; a local path where the call
//!    fetches from one; ssh with the pinned ssh where it fetches from the caller's own remote).
//!    [`pinned_tools::git_env`] adds `GIT_ATTR_NOSYSTEM` and `GIT_GRAFT_FILE=/dev/null`.
//! 2. A check, before any git runs in the repository, of the repository's own file, read by the
//!    pinned git with `config --file <gitdir>/config --no-includes --null --list` (which runs no
//!    program) and judged here. cake's own state clone ([`check_state_clone`]) may hold only the
//!    keys `init --bare` and one `remote add origin` write. The caller's repository
//!    ([`check_caller_repo`]) holds the user's own settings, so there only the keys that can run a
//!    program or redirect a transport refuse ([`denied`]). Either way a repository that holds a
//!    graft file, a `shallow` file, alternates, an `info/attributes` or a `commondir` refuses
//!    ([`FORBIDDEN`]); a linked worktree's own `commondir` is git's layout, and its common
//!    directory is checked in its place. A `config.worktree` refuses in the state clone; in the
//!    caller's repository its keys are judged as `config`'s are.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{Result, anyhow, bail};

use crate::pinned_tools;

/// Where a hardened git call may reach.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    /// https alone (a test build also lets a local path through: its remotes are on disk)
    Https,
    /// https, and a repository on this machine by its path (the scratch repository's fetch by id)
    Local,
    /// https, and ssh through the pinned ssh: a fetch from the caller's own named remote
    Remote,
}

/// The `-c` options of a hardened git call, in front of its subcommand.
pub fn args(reach: Reach) -> Result<Vec<String>> {
    let mut kv: Vec<String> = [
        "core.hooksPath=/dev/null",
        "core.fsmonitor=false",
        "core.askPass=",
        "gpg.ssh.defaultKeyCommand=",
        "core.attributesFile=/dev/null",
        "core.alternateRefsCommand=",
        "gc.auto=0",
        "maintenance.auto=false",
        // a fetch recurses into no submodule: a submodule's own repository and configuration
        // (`.git/modules/*`, `.gitmodules` of the fetched commits) are outside the checked one
        "submodule.recurse=false",
        "fetch.recurseSubmodules=false",
        "protocol.allow=never",
        "protocol.https.allow=always",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    kv.push(format!(
        "core.sshCommand={}",
        pinned_tools::git_ssh_command("")?
    ));
    if reach == Reach::Local || cfg!(any(test, feature = "test-tools")) {
        kv.push("protocol.file.allow=always".to_string());
    }
    if reach == Reach::Remote {
        kv.push("protocol.ssh.allow=always".to_string());
    }
    Ok(kv
        .into_iter()
        .flat_map(|v| ["-c".to_string(), v])
        .collect())
}

/// What every `git fetch` cake runs starts with: submodule recursion off as `-c` options (over
/// the repository's own file and over a fetched `.gitmodules`), then the subcommand and
/// `--no-recurse-submodules`. [`fetch`] is the one place a fetch's arguments are built
/// (`tests/seal_scan.rs` holds every other site to that).
pub const FETCH_PREFIX: [&str; 6] = [
    "-c",
    "submodule.recurse=false",
    "-c",
    "fetch.recurseSubmodules=false",
    "fetch",
    "--no-recurse-submodules",
];

/// The arguments of a `git fetch`: [`FETCH_PREFIX`], then `rest` (the fetch's own options, the
/// remote and the refspecs). Every fetch in cake goes through here, on whatever git it runs.
pub fn fetch<'a>(rest: &[&'a str]) -> Vec<&'a str> {
    let mut v: Vec<&'a str> = FETCH_PREFIX.to_vec();
    v.extend_from_slice(rest);
    v
}

/// Files of a git directory that change what git reads or runs: grafts, a shallow boundary,
/// alternates, an attributes file, and a pointer to another directory's objects and refs.
pub const FORBIDDEN: [&str; 5] =
    ["info/grafts", "shallow", "objects/info/alternates", "info/attributes", "commondir"];

/// The per-worktree configuration file. cake's own state clone may not hold one; in the caller's
/// repository its keys are read and judged like `config`'s (a fresh `actions/checkout` writes one).
pub const WORKTREE_CONFIG: &str = "config.worktree";

/// The keys cake's own state clone may hold: what `git init --bare` and `git remote add origin
/// <url>` write.
pub const STATE_CLONE_KEYS: [&str; 9] = [
    "core.repositoryformatversion",
    "core.filemode",
    "core.bare",
    "core.ignorecase",
    "core.precomposeunicode",
    "core.logallrefupdates",
    "remote.origin.url",
    "remote.origin.fetch",
    "extensions.objectformat",
];

fn refusal(gitdir: &Path, what: &str) -> anyhow::Error {
    anyhow!(
        "{} carries {} that cake does not run git under; nothing was run",
        gitdir.display(),
        crate::seal::redact(what)
    )
}

/// Refuse when `gitdir` holds any of [`FORBIDDEN`] (`commondir` aside when `allow_commondir`).
fn no_forbidden_files(gitdir: &Path, allow_commondir: bool) -> Result<()> {
    for f in FORBIDDEN {
        if allow_commondir && f == "commondir" {
            continue;
        }
        if std::fs::symlink_metadata(gitdir.join(f)).is_ok() {
            return Err(refusal(gitdir, &format!("the file `{f}`")));
        }
    }
    Ok(())
}

/// The keys of `<gitdir>/config` as git lists them (section and key name lowercased, a
/// subsection as written), read by the pinned git, sealed, with no includes followed: reading
/// runs no program. No file, no keys.
pub fn config_keys(gitdir: &Path, home: &Path) -> Result<Vec<String>> {
    file_keys(gitdir, "config", home)
}

/// The keys of `<gitdir>/<name>`, read as [`config_keys`] reads `config`. No file, no keys.
fn file_keys(gitdir: &Path, name: &str, home: &Path) -> Result<Vec<String>> {
    let file = gitdir.join(name);
    match std::fs::symlink_metadata(&file) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => bail!("{}: {e}; nothing was run", file.display()),
    }
    let o = pinned_tools::sealed_git(home)?
        .current_dir("/")
        .args(["config", "--file"])
        .arg(&file)
        .args(["--no-includes", "--null", "--list"])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| anyhow!("run git config --list: {e}"))?;
    if !o.status.success() {
        bail!(
            "the configuration of {} cannot be read ({}); nothing was run",
            gitdir.display(),
            crate::seal::redact(String::from_utf8_lossy(&o.stderr).trim())
        );
    }
    Ok(keys_of(&o.stdout))
}

/// `config --null --list` output: entries end in NUL, and a key is followed by a newline and its
/// value, or by nothing (a key with no value).
fn keys_of(listed: &[u8]) -> Vec<String> {
    listed
        .split(|b| *b == 0)
        .filter(|e| !e.is_empty())
        .map(|e| {
            let key = e.split(|b| *b == b'\n').next().unwrap_or(e);
            String::from_utf8_lossy(key).into_owned()
        })
        .collect()
}

/// cake's own state clone, `gitdir` (bare: the clone's directory is its git directory): no
/// [`FORBIDDEN`] file, and no key but [`STATE_CLONE_KEYS`]. Run before every git call in it.
pub fn check_state_clone(gitdir: &Path, home: &Path) -> Result<()> {
    no_forbidden_files(gitdir, false)?;
    if std::fs::symlink_metadata(gitdir.join(WORKTREE_CONFIG)).is_ok() {
        return Err(refusal(gitdir, &format!("the file `{WORKTREE_CONFIG}`")));
    }
    for k in config_keys(gitdir, home)? {
        if !STATE_CLONE_KEYS.contains(&k.as_str()) {
            return Err(refusal(gitdir, &format!("the setting `{k}`")));
        }
    }
    Ok(())
}

/// Can this key of a repository's own configuration run a program or redirect a transport? Its
/// section and name are compared without case (git lowercases them; a subsection keeps its case,
/// and is lowercased here too, which only refuses more).
pub fn denied(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    let (section, rest) = k.split_once('.').unwrap_or((k.as_str(), ""));
    let has_sub = rest.contains('.');
    let name = rest.rsplit('.').next().unwrap_or(rest);
    match section {
        "include" | "includeif" | "url" | "http" | "credential" | "protocol" | "filter"
        | "uploadpack" => true,
        // the programs a signature runs; `gpg.format` and the allowed-signers file run nothing
        // (the signing call names its format and program itself)
        "gpg" => matches!(name, "program" | "defaultkeycommand"),
        "core" => {
            !has_sub
                && matches!(
                    name,
                    "hookspath"
                        | "fsmonitor"
                        | "sshcommand"
                        | "gitproxy"
                        | "askpass"
                        | "alternaterefscommand"
                        | "pager"
                        | "editor"
                )
        }
        "sequence" => !has_sub && name == "editor",
        "merge" => has_sub && name == "driver",
        "diff" => (has_sub && matches!(name, "textconv" | "command")) || (!has_sub && name == "external"),
        "remote" => has_sub && matches!(name, "uploadpack" | "receivepack" | "proxy" | "vcs"),
        _ => false,
    }
}

/// The git directory and common directory of the repository at `repo`, absolute, read by
/// `rev-parse` (which runs no program), sealed and hardened.
fn git_dirs(repo: &Path, home: &Path) -> Result<(PathBuf, PathBuf)> {
    git_dirs_if_any(repo, home)?.ok_or_else(|| {
        anyhow!(
            "{} is not in a git repository; nothing was run",
            repo.display()
        )
    })
}

/// [`git_dirs`], or `None` when `repo` is in no repository at all (git's own answer, exit 128 and
/// "not a git repository", in the C locale the sealed git runs in): then no repository
/// configuration exists for git to read there. Any other failure is an error.
fn git_dirs_if_any(repo: &Path, home: &Path) -> Result<Option<(PathBuf, PathBuf)>> {
    let o = pinned_tools::sealed_git(home)?
        .args(args(Reach::Https)?)
        .arg("-C")
        .arg(repo)
        .args([
            "rev-parse",
            "--path-format=absolute",
            "--absolute-git-dir",
            "--git-common-dir",
        ])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| anyhow!("run git rev-parse: {e}"))?;
    if o.status.code() == Some(128)
        && String::from_utf8_lossy(&o.stderr).starts_with("fatal: not a git repository")
    {
        return Ok(None);
    }
    if !o.status.success() {
        bail!(
            "{} is not a repository git can read ({}); nothing was run",
            repo.display(),
            crate::seal::redact(String::from_utf8_lossy(&o.stderr).trim())
        );
    }
    let out = String::from_utf8(o.stdout).map_err(|_| anyhow!("git printed a path that is not text"))?;
    let dirs = path_lines(&out, 2)
        .map_err(|e| anyhow!("{e}: the git directories of {}; nothing was run", repo.display()))?;
    Ok(Some((PathBuf::from(dirs[0]), PathBuf::from(dirs[1]))))
}

/// `n` paths git printed one to a line (`rev-parse --absolute-git-dir --git-common-dir`), each
/// without the newline git ends it with. A path that holds a newline cannot be told apart from two
/// lines, so any answer that is not exactly `n` non-empty lines, each ended by one newline, is
/// refused: no path is guessed, and no configuration is read from a guessed directory.
pub fn path_lines(out: &str, n: usize) -> Result<Vec<&str>> {
    let body = out.strip_suffix('\n').unwrap_or(out);
    let paths: Vec<&str> = body.split('\n').collect();
    if paths.len() != n || paths.iter().any(|p| p.is_empty()) {
        bail!(
            "git printed {} line(s) where {n} path(s) were asked for: a path with a newline in it, or no path, is refused",
            body.split('\n').count()
        );
    }
    Ok(paths)
}

/// The one path git printed on its own line (`rev-parse --show-toplevel`, `--git-common-dir`,
/// `--git-path`): [`path_lines`] for one path.
pub fn one_path(out: &str) -> Result<&str> {
    Ok(path_lines(out, 1)?[0])
}

/// The caller's repository at `repo`: no [`FORBIDDEN`] file in its git directory or its common
/// directory, and no [`denied`] key in its configuration. Run before any git runs there.
pub fn check_caller_repo(repo: &Path, home: &Path) -> Result<()> {
    let (gitdir, common) = git_dirs(repo, home)?;
    check_dirs(&gitdir, &common, home)
}

/// [`check_caller_repo`] for a verb that may run outside any repository (`cake land` of a plan
/// file): where git finds no repository at `repo` there is no repository configuration to check,
/// and nothing to refuse; where it finds one, that one is checked, before any other git runs.
pub fn check_caller_repo_if_any(repo: &Path, home: &Path) -> Result<()> {
    match git_dirs_if_any(repo, home)? {
        None => Ok(()),
        Some((gitdir, common)) => check_dirs(&gitdir, &common, home),
    }
}

/// The pinned git, sealed, to run in the repository at `repo` on a plan, signature or
/// signed-target path: that repository's own configuration is checked first
/// ([`check_caller_repo`]), then the git is built with [`args`] (https alone) over it, `-C repo`
/// and no input. Every git the signing modules run in a repository is built here or by
/// [`checked_transport_git`] (`tests/seal_scan.rs` holds them to it).
pub fn checked_git(repo: &Path, home: &Path) -> Result<std::process::Command> {
    check_caller_repo(repo, home)?;
    let mut c = pinned_tools::sealed_git(home)?;
    c.args(args(Reach::Https)?).arg("-C").arg(repo).stdin(Stdio::null());
    Ok(c)
}

/// The pinned transport git (the pinned gh as its one credential helper, the pinned ssh) to run in
/// the repository at `repo`, after [`check_caller_repo`] on it: a signed target's fetch. The caller
/// adds its own transport limits; a fetch's arguments still come from [`fetch`].
pub fn checked_transport_git(repo: &Path, home: &Path) -> Result<std::process::Command> {
    check_caller_repo(repo, home)?;
    let mut c = pinned_tools::transport_git(home)?;
    c.arg("-C").arg(repo).stdin(Stdio::null());
    Ok(c)
}

fn check_dirs(gitdir: &Path, common: &Path, home: &Path) -> Result<()> {
    let (gitdir, common) = (gitdir.to_path_buf(), common.to_path_buf());
    let linked = gitdir != common;
    no_forbidden_files(&gitdir, linked)?;
    if linked {
        no_forbidden_files(&common, false)?;
    }
    for dir in if linked { vec![&gitdir, &common] } else { vec![&gitdir] } {
        let keys = [config_keys(dir, home)?, file_keys(dir, WORKTREE_CONFIG, home)?];
        for k in keys.concat() {
            if denied(&k) {
                return Err(refusal(dir, &format!("the setting `{k}`")));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, a: &[&str]) {
        let o = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(a)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(o.status.success(), "git {a:?}: {}", String::from_utf8_lossy(&o.stderr));
    }

    #[test]
    fn the_keys_that_run_a_program_or_redirect_a_transport_are_denied() {
        for k in [
            "include.path",
            "includeIf.gitdir:/x/.path",
            "url.https://evil/.insteadof",
            "http.proxy",
            "credential.helper",
            "gpg.program",
            "gpg.ssh.program",
            "gpg.ssh.defaultkeycommand",
            "gpg.ssh.defaultKeyCommand",
            "protocol.allow",
            "filter.lfs.smudge",
            "uploadpack.packobjectshook",
            "core.hookspath",
            "core.fsmonitor",
            "core.sshCommand",
            "core.gitproxy",
            "core.askpass",
            "core.alternaterefscommand",
            "core.pager",
            "core.editor",
            "sequence.editor",
            "merge.x.driver",
            "diff.x.textconv",
            "diff.x.command",
            "diff.external",
            "remote.origin.uploadpack",
            "remote.origin.receivepack",
            "remote.origin.proxy",
            "remote.origin.vcs",
        ] {
            assert!(denied(k), "{k}");
        }
        for k in [
            "user.name",
            "user.email",
            "user.signingkey",
            "branch.x.remote",
            "branch.x.merge",
            "remote.origin.url",
            "remote.origin.fetch",
            "core.bare",
            "core.repositoryformatversion",
            "gpg.format",
            "gpg.ssh.allowedsignersfile",
            "commit.gpgsign",
            "merge.ff",
            "diff.renames",
        ] {
            assert!(!denied(k), "{k}");
        }
    }

    #[test]
    fn config_lists_keys_with_and_without_values() {
        assert_eq!(
            keys_of(b"core.bare\nfalse\0core.x\0remote.o.url\nhttps://h/x\nmore\0"),
            ["core.bare", "core.x", "remote.o.url"]
        );
    }

    #[test]
    fn the_caller_repo_denylist_refuses_a_key_command_and_an_ssh_command_and_passes_the_users_own() {
        let home = tempfile::tempdir().unwrap();
        for (k, v, refused) in [
            ("gpg.ssh.defaultKeyCommand", "touch /nonexistent/marker", true),
            ("core.sshCommand", "touch /nonexistent/marker", true),
            ("user.name", "t", false),
            ("branch.x.remote", "origin", false),
        ] {
            let d = tempfile::tempdir().unwrap();
            git(d.path(), &["init", "-q"]);
            git(d.path(), &["config", k, v]);
            let r = check_caller_repo(d.path(), home.path());
            assert_eq!(r.is_err(), refused, "{k}: {r:?}");
            if let Err(e) = r {
                let e = format!("{e:#}");
                assert!(e.contains("nothing was run"), "{e}");
            }
        }
    }

    #[test]
    fn a_caller_repo_with_a_graft_file_refuses() {
        let home = tempfile::tempdir().unwrap();
        let d = tempfile::tempdir().unwrap();
        git(d.path(), &["init", "-q"]);
        std::fs::create_dir_all(d.path().join(".git/info")).unwrap();
        std::fs::write(d.path().join(".git/info/grafts"), "").unwrap();
        let e = format!("{:#}", check_caller_repo(d.path(), home.path()).unwrap_err());
        assert!(e.contains("info/grafts"), "{e}");
    }

    #[test]
    fn a_caller_repos_per_worktree_configuration_is_judged_by_its_keys_and_a_state_clone_refuses_it() {
        let home = tempfile::tempdir().unwrap();
        let d = tempfile::tempdir().unwrap();
        git(d.path(), &["init", "-q"]);
        let wt = d.path().join(".git/config.worktree");
        std::fs::write(&wt, "[core]\n\tsparseCheckout = false\n").unwrap();
        check_caller_repo(d.path(), home.path()).unwrap();
        std::fs::write(&wt, "[core]\n\tfsmonitor = /bin/true\n").unwrap();
        let e = format!("{:#}", check_caller_repo(d.path(), home.path()).unwrap_err());
        assert!(e.contains("`core.fsmonitor`"), "{e}");
        let b = tempfile::tempdir().unwrap();
        git(b.path(), &["init", "-q", "--bare"]);
        std::fs::write(b.path().join("config.worktree"), "").unwrap();
        let e = format!("{:#}", check_state_clone(b.path(), home.path()).unwrap_err());
        assert!(e.contains("config.worktree"), "{e}");
    }

    #[test]
    fn a_state_clone_holds_only_what_init_and_one_remote_write() {
        let home = tempfile::tempdir().unwrap();
        let d = tempfile::tempdir().unwrap();
        git(d.path(), &["init", "-q", "--bare"]);
        git(d.path(), &["remote", "add", "origin", "https://github.com/o/r.git"]);
        check_state_clone(d.path(), home.path()).unwrap();
        git(d.path(), &["config", "user.name", "t"]);
        let e = format!("{:#}", check_state_clone(d.path(), home.path()).unwrap_err());
        assert!(e.contains("`user.name`"), "{e}");
    }

    #[test]
    fn a_refusal_names_a_url_key_without_its_userinfo() {
        let home = tempfile::tempdir().unwrap();
        let d = tempfile::tempdir().unwrap();
        git(d.path(), &["init", "-q", "--bare"]);
        git(
            d.path(),
            &["config", "url.https://user:secret@host/x.insteadOf", "https://github.com/"],
        );
        let e = format!("{:#}", check_state_clone(d.path(), home.path()).unwrap_err());
        assert!(e.contains("url.https://host/x") && !e.contains("user:secret"), "{e}");
    }

    #[test]
    fn a_path_answer_must_be_exactly_its_lines() {
        assert_eq!(path_lines("/a/.git\n/a/.git\n", 2).unwrap(), ["/a/.git", "/a/.git"]);
        assert_eq!(one_path("/a\n").unwrap(), "/a");
        assert_eq!(one_path("/a").unwrap(), "/a");
        // a directory named "x\n/evil" printed by git reads as two lines: refused, never guessed
        for (out, n) in [("/x\n/evil/.git\n/x\n/evil/.git\n", 2), ("/x\n/evil\n", 1), ("\n", 1), ("", 1), ("/a\n\n", 2)] {
            assert!(path_lines(out, n).is_err(), "{out:?} for {n}");
        }
    }

    #[test]
    fn a_repository_whose_path_holds_a_newline_is_refused_before_any_configuration_is_read() {
        let home = tempfile::tempdir().unwrap();
        let d = tempfile::tempdir().unwrap();
        let ok = d.path().join("plain");
        std::fs::create_dir(&ok).unwrap();
        git(&ok, &["init", "-q"]);
        check_caller_repo(&ok, home.path()).unwrap();
        let odd = d.path().join("x\nevil");
        std::fs::create_dir(&odd).unwrap();
        git(&odd, &["init", "-q"]);
        let e = format!("{:#}", check_caller_repo(&odd, home.path()).unwrap_err());
        assert!(e.contains("a path with a newline in it") && e.contains("nothing was run"), "{e}");
        let e = format!("{:#}", check_caller_repo_if_any(&odd, home.path()).unwrap_err());
        assert!(e.contains("a path with a newline in it"), "{e}");
    }

    #[test]
    fn outside_any_repository_there_is_nothing_to_check_and_inside_one_it_is_checked() {
        let home = tempfile::tempdir().unwrap();
        let none = tempfile::tempdir().unwrap();
        check_caller_repo_if_any(none.path(), home.path()).unwrap();
        assert!(check_caller_repo(none.path(), home.path()).is_err());
        let d = tempfile::tempdir().unwrap();
        git(d.path(), &["init", "-q"]);
        check_caller_repo_if_any(d.path(), home.path()).unwrap();
        git(d.path(), &["config", "core.sshCommand", "/bin/sh -c 'touch /tmp/x'"]);
        let e = format!("{:#}", check_caller_repo_if_any(d.path(), home.path()).unwrap_err());
        assert!(e.to_lowercase().contains("core.sshcommand"), "{e}");
    }

    #[test]
    fn every_hardened_call_carries_the_overrides() {
        let a = args(Reach::Https).unwrap();
        for kv in [
            "core.hooksPath=/dev/null",
            "core.fsmonitor=false",
            "gpg.ssh.defaultKeyCommand=",
            "submodule.recurse=false",
            "fetch.recurseSubmodules=false",
            "protocol.allow=never",
            "protocol.https.allow=always",
        ] {
            assert!(a.iter().any(|x| x == kv), "{kv}: {a:?}");
        }
        assert!(!a.iter().any(|x| x == "protocol.ssh.allow=always"));
        assert!(args(Reach::Remote).unwrap().iter().any(|x| x == "protocol.ssh.allow=always"));
        assert!(args(Reach::Local).unwrap().iter().any(|x| x == "protocol.file.allow=always"));
    }
}
