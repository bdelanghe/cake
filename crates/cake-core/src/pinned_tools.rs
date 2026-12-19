//! The programs cake runs by one exact path on its signed and landing paths, fixed when cake is
//! built: the nix build (flake.nix, cake#441) sets `CAKE_GIT_BIN`, `CAKE_GH_BIN` and
//! `CAKE_SSH_BIN` to store paths, and they are compiled in here. Nothing at run time chooses
//! them: no PATH, no profile under the home, no fallback.
//!
//! Each baked value is checked before it is used, and anything else refuses, naming the
//! variable. A value must be absolute, under `/nix/store/`, free of `..`, whitespace and control
//! characters, and name an executable regular file; symlinks are followed only while they stay
//! in the store. A cake built without a value (a plain `cargo build`) refuses: "this cake was
//! built without its pinned git; build it with nix".
//!
//! A test build (cake-core's own unit tests, or feature `test-tools`, which only cake's
//! `test-signers` turns on) takes the bare name instead when nothing is baked, so the offline tests run their stand-ins. The packaged
//! binary never has that feature.

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use anyhow::{Result, anyhow, bail};

/// Where every pinned program must live.
pub const STORE: &str = "/nix/store";

/// git's store path, as the nix build compiled it in.
pub const GIT: Option<&str> = option_env!("CAKE_GIT_BIN");

/// gh's store path, as the nix build compiled it in.
pub const GH: Option<&str> = option_env!("CAKE_GH_BIN");

/// ssh's store path, as the nix build compiled it in.
pub const SSH: Option<&str> = option_env!("CAKE_SSH_BIN");

/// The most symlinks followed from a baked path.
const MAX_LINKS: usize = 40;

/// `value` (the baked `var`) checked against `store`: the path of an executable regular file in
/// the store, or the refusal, which names `var`.
pub fn check(var: &str, value: Option<&str>, store: &Path) -> Result<PathBuf> {
    let name = var
        .trim_start_matches("CAKE_")
        .trim_end_matches("_BIN")
        .to_ascii_lowercase();
    let Some(v) = value.filter(|v| !v.is_empty()) else {
        bail!("this cake was built without its pinned {name}; build it with nix ({var} is not set)");
    };
    if v.chars().any(|c| c.is_whitespace() || c.is_control()) {
        bail!("{var} holds whitespace or a control character; build cake with nix");
    }
    let p = Path::new(v);
    if !p.is_absolute() {
        bail!("{var} is {v:?}, which is not an absolute path; build cake with nix");
    }
    if p.components().any(|c| c == Component::ParentDir) {
        bail!("{var} is {v:?}, which holds `..`; build cake with nix");
    }
    if !in_store(p, store) {
        bail!("{var} is {v:?}, which is not under {}/; build cake with nix", store.display());
    }
    let mut at = p.to_path_buf();
    let mut hops = 0;
    loop {
        let m = std::fs::symlink_metadata(&at)
            .map_err(|e| anyhow!("{var} names {}, which is not there ({e}); build cake with nix", at.display()))?;
        if !m.file_type().is_symlink() {
            break;
        }
        hops += 1;
        if hops > MAX_LINKS {
            bail!("{var}: more than {MAX_LINKS} symlinks from {v:?}; build cake with nix");
        }
        let to = std::fs::read_link(&at)?;
        let next = lexical(&if to.is_absolute() {
            to
        } else {
            at.parent().unwrap_or(store).join(to)
        });
        if !in_store(&next, store) {
            bail!(
                "{var}: {} links to {}, which is not under {}/; build cake with nix",
                at.display(),
                next.display(),
                store.display()
            );
        }
        at = next;
    }
    // a directory on the way may itself be a link: where the file really is must be the store too
    let real = at.canonicalize()?;
    let real_store = store.canonicalize()?;
    if !in_store(&real, &real_store) {
        bail!("{var}: {v:?} resolves to {}, which is not under {}/; build cake with nix", real.display(), store.display());
    }
    let m = std::fs::metadata(&real)?;
    use std::os::unix::fs::PermissionsExt;
    if !m.is_file() {
        bail!("{var}: {} is not a regular file; build cake with nix", real.display());
    }
    if m.permissions().mode() & 0o111 == 0 {
        bail!("{var}: {} is not executable; build cake with nix", real.display());
    }
    Ok(real)
}

/// Is `p` strictly inside `store` (lexically)?
fn in_store(p: &Path, store: &Path) -> bool {
    p != store && p.starts_with(store)
}

/// `p` with `.` dropped and each `..` taking off the component before it: a link's target as a
/// path, without reading the disk.
fn lexical(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    out
}

fn resolve(var: &str, baked: Option<&'static str>, bare: &str) -> Result<PathBuf> {
    #[cfg(any(test, feature = "test-tools"))]
    if baked.is_none_or(str::is_empty) {
        return Ok(PathBuf::from(bare));
    }
    let _ = bare;
    check(var, baked, Path::new(STORE))
}

/// git's pinned path, or the refusal.
pub fn git() -> Result<PathBuf> {
    resolve("CAKE_GIT_BIN", GIT, "git")
}

/// gh's pinned path, or the refusal.
pub fn gh() -> Result<PathBuf> {
    resolve("CAKE_GH_BIN", GH, "gh")
}

/// ssh's pinned path, or the refusal.
pub fn ssh() -> Result<PathBuf> {
    resolve("CAKE_SSH_BIN", SSH, "ssh")
}

/// A `Command` for the pinned git.
pub fn git_command() -> Result<Command> {
    Ok(Command::new(git()?))
}

/// What every sealed child of a pinned tool starts from, after `env_clear`: `HOME` (`home`, the
/// account's, from the password database, never the caller's), a `PATH` of the system's own
/// directories only (the tools are run by their pinned paths and look nothing up), and the C
/// locale. None of the caller's variables (`GIT_*`, `GH_*`, `GITHUB_TOKEN`, `XDG_*`, `BASH_ENV`,
/// `ENV`, `LD_PRELOAD`, `DYLD_*`, its `PATH`, its `HOME`) reaches one.
pub fn base_env(home: &Path) -> Vec<(String, OsString)> {
    vec![
        ("HOME".to_string(), home.as_os_str().to_os_string()),
        ("PATH".to_string(), OsString::from("/usr/bin:/bin")),
        ("LANG".to_string(), OsString::from("C")),
        ("LC_ALL".to_string(), OsString::from("C")),
    ]
}

/// A sealed git's: [`base_env`], no system and no global configuration (the repository's own is
/// the only one read), no prompt, no replacement objects.
pub fn git_env(home: &Path) -> Vec<(String, OsString)> {
    let mut e = base_env(home);
    for (k, v) in [
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ("GIT_TERMINAL_PROMPT", "0"),
        ("GIT_NO_REPLACE_OBJECTS", "1"),
    ] {
        e.push((k.to_string(), OsString::from(v)));
    }
    e
}

/// git's `GIT_SSH_COMMAND` for the pinned ssh, with `options` after it: git runs that ssh and
/// no ssh on PATH. (The store path holds no whitespace: [`check`].)
pub fn git_ssh_command(options: &str) -> Result<String> {
    let ssh = ssh()?;
    Ok(if options.is_empty() {
        ssh.display().to_string()
    } else {
        format!("{} {options}", ssh.display())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A store with `x-git/bin/git` (executable), `x-git/bin/plain` (not executable),
    /// `x-git/bin/dir`, `x-git/bin/rel` -> `../libexec/git`, and an executable outside it.
    fn store() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let s = d.path().join("store");
        let bin = s.join("x-git/bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(s.join("x-git/libexec")).unwrap();
        std::fs::create_dir_all(bin.join("dir")).unwrap();
        let exe = |p: &Path| {
            std::fs::write(p, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        exe(&bin.join("git"));
        exe(&s.join("x-git/libexec/git"));
        std::fs::write(bin.join("plain"), "").unwrap();
        std::fs::set_permissions(bin.join("plain"), std::fs::Permissions::from_mode(0o644)).unwrap();
        std::os::unix::fs::symlink("../libexec/git", bin.join("rel")).unwrap();
        let outside = d.path().join("evil");
        exe(&outside);
        std::os::unix::fs::symlink(&outside, bin.join("out")).unwrap();
        (d, s, outside)
    }

    fn refused(value: Option<&str>, store: &Path) -> String {
        format!("{:#}", check("CAKE_GIT_BIN", value, store).unwrap_err())
    }

    #[test]
    fn a_baked_store_path_to_an_executable_is_taken() {
        let (_d, s, _) = store();
        let p = format!("{}/x-git/bin/git", s.display());
        assert!(check("CAKE_GIT_BIN", Some(&p), &s).unwrap().ends_with("x-git/bin/git"));
    }

    #[test]
    fn a_link_that_stays_in_the_store_is_followed() {
        let (_d, s, _) = store();
        let p = format!("{}/x-git/bin/rel", s.display());
        assert!(check("CAKE_GIT_BIN", Some(&p), &s).unwrap().ends_with("x-git/libexec/git"));
    }

    #[test]
    fn a_tool_not_compiled_in_is_refused() {
        let s = Path::new(STORE);
        for missing in [None, Some("")] {
            let e = refused(missing, s);
            assert!(e.starts_with("this cake was built without its pinned git; build it with nix"), "{e}");
            assert!(e.contains("CAKE_GIT_BIN"), "{e}");
        }
    }

    #[test]
    fn a_relative_path_is_refused() {
        let e = refused(Some("nix/store/x-git/bin/git"), Path::new(STORE));
        assert!(e.contains("CAKE_GIT_BIN") && e.contains("not an absolute path"), "{e}");
    }

    #[test]
    fn a_path_outside_the_store_is_refused() {
        let e = refused(Some("/usr/bin/git"), Path::new(STORE));
        assert!(e.contains("CAKE_GIT_BIN") && e.contains("not under /nix/store/"), "{e}");
        let e = refused(Some("/nix/store"), Path::new(STORE));
        assert!(e.contains("not under /nix/store/"), "{e}");
    }

    #[test]
    fn a_path_with_dot_dot_is_refused() {
        let e = refused(Some("/nix/store/x-git/../../usr/bin/git"), Path::new(STORE));
        assert!(e.contains("CAKE_GIT_BIN") && e.contains("`..`"), "{e}");
    }

    #[test]
    fn a_path_with_whitespace_is_refused() {
        let e = refused(Some("/nix/store/x-git/bin/git --upload-pack=evil"), Path::new(STORE));
        assert!(e.contains("CAKE_GIT_BIN") && e.contains("whitespace"), "{e}");
    }

    #[test]
    fn a_path_with_a_control_character_is_refused() {
        let e = refused(Some("/nix/store/x-git/bin/git\u{1b}"), Path::new(STORE));
        assert!(e.contains("CAKE_GIT_BIN") && e.contains("control character"), "{e}");
    }

    #[test]
    fn a_path_that_is_not_there_is_refused() {
        let (_d, s, _) = store();
        let e = refused(Some(&format!("{}/x-git/bin/none", s.display())), &s);
        assert!(e.contains("CAKE_GIT_BIN") && e.contains("not there"), "{e}");
    }

    #[test]
    fn a_directory_is_refused() {
        let (_d, s, _) = store();
        let e = refused(Some(&format!("{}/x-git/bin/dir", s.display())), &s);
        assert!(e.contains("CAKE_GIT_BIN") && e.contains("not a regular file"), "{e}");
    }

    #[test]
    fn a_file_that_is_not_executable_is_refused() {
        let (_d, s, _) = store();
        let e = refused(Some(&format!("{}/x-git/bin/plain", s.display())), &s);
        assert!(e.contains("CAKE_GIT_BIN") && e.contains("not executable"), "{e}");
    }

    #[test]
    fn a_link_that_leaves_the_store_is_refused() {
        let (_d, s, _) = store();
        let e = refused(Some(&format!("{}/x-git/bin/out", s.display())), &s);
        assert!(e.contains("CAKE_GIT_BIN") && e.contains("links to"), "{e}");
    }
}
