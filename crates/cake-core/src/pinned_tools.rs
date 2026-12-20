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
//! A test build (cake-core's own unit tests, or feature `test-tools`, which only cake's tests turn
//! on: its dev-dependency and its `test-signers`) takes the program from the caller's `PATH`
//! instead, baked or not, so the offline tests run their stand-ins; it also lets the test's own
//! git configuration and identity through ([`git_env`]). The packaged binary never has that
//! feature, so it reads no variable for any of this.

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

/// sh's store path, as the nix build compiled it in.
pub const SH: Option<&str> = option_env!("CAKE_SH_BIN");

/// tar's store path, as the nix build compiled it in.
pub const TAR: Option<&str> = option_env!("CAKE_TAR_BIN");

/// cp's store path, as the nix build compiled it in.
pub const CP: Option<&str> = option_env!("CAKE_CP_BIN");

/// chmod's store path, as the nix build compiled it in.
pub const CHMOD: Option<&str> = option_env!("CAKE_CHMOD_BIN");

/// kill's store path, as the nix build compiled it in.
pub const KILL: Option<&str> = option_env!("CAKE_KILL_BIN");

/// ps's store path, as the nix build compiled it in.
pub const PS: Option<&str> = option_env!("CAKE_PS_BIN");

/// bwrap's store path, as the nix build compiled it in (Linux only: the box worker's home-checks
/// sandbox, cake#425). A build for another system has none, and home-checks refuses there.
pub const BWRAP: Option<&str> = option_env!("CAKE_BWRAP_BIN");

/// Whether this is a test build (cake-core's own tests, or feature `test-tools`, which only the
/// tests' dev-dependencies and cake's `test-signers` turn on): only then are stand-ins (a PATH
/// lookup, `CAKE_GH`) honoured. The packaged binary is never one.
pub const STAND_INS: bool = cfg!(any(test, feature = "test-tools"));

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
    {
        // the stand-in the test put first on its PATH, found here (the sealed child's own PATH is
        // the system's alone, so a bare name would not find it there)
        let _ = (var, baked);
        let path = std::env::var_os("PATH").unwrap_or_default();
        return Ok(std::env::split_paths(&path)
            .map(|d| d.join(bare))
            .find(|p| p.is_file())
            .unwrap_or_else(|| PathBuf::from(bare)));
    }
    #[cfg(not(any(test, feature = "test-tools")))]
    {
        let _ = bare;
        check(var, baked, Path::new(STORE))
    }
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

/// sh's pinned path, or the refusal. Only the shell is pinned; the command text it runs is the
/// caller's own, as each site says.
pub fn sh() -> Result<PathBuf> {
    resolve("CAKE_SH_BIN", SH, "sh")
}

/// tar's pinned path, or the refusal.
pub fn tar() -> Result<PathBuf> {
    resolve("CAKE_TAR_BIN", TAR, "tar")
}

/// cp's pinned path, or the refusal.
pub fn cp() -> Result<PathBuf> {
    resolve("CAKE_CP_BIN", CP, "cp")
}

/// chmod's pinned path, or the refusal.
pub fn chmod() -> Result<PathBuf> {
    resolve("CAKE_CHMOD_BIN", CHMOD, "chmod")
}

/// kill's pinned path, or the refusal.
pub fn kill() -> Result<PathBuf> {
    resolve("CAKE_KILL_BIN", KILL, "kill")
}

/// ps's pinned path, or the refusal.
pub fn ps() -> Result<PathBuf> {
    resolve("CAKE_PS_BIN", PS, "ps")
}

/// bwrap's pinned path, or the refusal.
pub fn bwrap() -> Result<PathBuf> {
    resolve("CAKE_BWRAP_BIN", BWRAP, "bwrap")
}

/// The pinned bwrap, its environment cleared, then only the variables of `pass` copied in from
/// this process (bwrap hands its environment to the program it runs; the site names its list).
/// It refuses unless the path names an existing file, so a missing bwrap stops the job before
/// anything runs and the sandboxed program never runs without it.
pub fn sealed_bwrap(pass: &[&str]) -> Result<Command> {
    let path = bwrap()?;
    if !(path.is_absolute() && path.is_file()) {
        bail!("bwrap is not available ({}); nothing was run", path.display());
    }
    let mut c = Command::new(path);
    c.env_clear();
    pass_env(&mut c, pass);
    Ok(c)
}

/// A `Command` for the pinned git.
pub fn git_command() -> Result<Command> {
    Ok(Command::new(git()?))
}

/// What a sealed system tool (`tar`, `cp`, `chmod`, `kill`, `ps`, `sh`) starts from after
/// `env_clear`: a `PATH` of the system's own directories and the C locale. No `HOME` and none of
/// the caller's variables.
pub fn tool_env() -> Vec<(String, OsString)> {
    vec![
        ("PATH".to_string(), OsString::from("/usr/bin:/bin")),
        ("LANG".to_string(), OsString::from("C")),
        ("LC_ALL".to_string(), OsString::from("C")),
    ]
}

/// `program` (a pinned path), the caller's environment cleared, then [`tool_env`] alone.
fn sealed_tool(program: PathBuf) -> Command {
    let mut c = Command::new(program);
    c.env_clear().envs(tool_env());
    c
}

/// The pinned sh, sealed ([`tool_env`] alone). The caller adds the arguments (`-c <text>`) and
/// any variable that one command needs, naming each at its site.
pub fn sealed_sh() -> Result<Command> {
    Ok(sealed_tool(sh()?))
}

/// Variables a plan's own command text (a gate or a check, run as `sh -c <text>`) gets back from
/// the caller: the text names the caller's own tools by bare name, so it needs the caller's
/// `PATH` and the toolchain homes; no token, no `GIT_*`, nothing else.
pub const PLAN_SH_PASS: &[&str] = &[
    "PATH",
    "HOME",
    "TMPDIR",
    "LANG",
    "LC_ALL",
    "CARGO_HOME",
    "RUSTUP_HOME",
    "CARGO_TARGET_DIR",
    "RUSTUP_TOOLCHAIN",
];

/// The pinned sh for a plan's command text: sealed, then [`PLAN_SH_PASS`] copied back in from
/// this process. The shell is pinned; the text it runs is the plan's own.
pub fn plan_sh() -> Result<Command> {
    let mut c = sealed_sh()?;
    pass_env(&mut c, PLAN_SH_PASS);
    Ok(c)
}

/// The pinned tar, sealed ([`tool_env`] alone).
pub fn sealed_tar() -> Result<Command> {
    Ok(sealed_tool(tar()?))
}

/// The pinned cp, sealed ([`tool_env`] alone).
pub fn sealed_cp() -> Result<Command> {
    Ok(sealed_tool(cp()?))
}

/// The pinned chmod, sealed ([`tool_env`] alone).
pub fn sealed_chmod() -> Result<Command> {
    Ok(sealed_tool(chmod()?))
}

/// The pinned kill, sealed ([`tool_env`] alone).
pub fn sealed_kill() -> Result<Command> {
    Ok(sealed_tool(kill()?))
}

/// The pinned ps, sealed ([`tool_env`] alone).
pub fn sealed_ps() -> Result<Command> {
    Ok(sealed_tool(ps()?))
}

/// Copy each variable of `pass` that is set in this process's environment onto `c`; a variable
/// that is not set is not passed. Nothing else of the environment reaches `c`.
pub fn pass_env(c: &mut Command, pass: &[&str]) {
    for k in pass {
        if let Some(v) = std::env::var_os(k) {
            c.env(k, v);
        }
    }
}

/// cake running itself: this executable (`std::env::current_exe`), its environment cleared, then
/// only the variables of `pass` copied in from this process. Every site names its own list in its
/// doc comment; nothing else (no token, no `GIT_*`, no `PATH`) reaches the child.
pub fn cake_self(pass: &[&str]) -> Result<Command> {
    let exe = std::env::current_exe().map_err(|e| anyhow!("cake cannot find its own executable: {e}"))?;
    let mut c = Command::new(exe);
    c.env_clear();
    pass_env(&mut c, pass);
    Ok(c)
}

/// `cake_self`, except that a test build runs `stand_in` (a script standing for cake) when one is
/// given. A release build ignores `stand_in` and always runs this executable.
pub fn cake_self_or_stand_in(stand_in: &str, pass: &[&str]) -> Result<Command> {
    if STAND_INS && !stand_in.is_empty() {
        let mut c = Command::new(stand_in);
        c.env_clear();
        pass_env(&mut c, pass);
        return Ok(c);
    }
    cake_self(pass)
}

/// A program the caller names by design (a flag, a configured command), run by the absolute path
/// the caller gave: a relative path or a bare name is refused, naming it, and no lookup happens.
/// The environment is cleared, then only the variables of `pass` are copied in from this process;
/// every site names its list. None of this is on cake's signed or landing paths: the landing
/// paths reach no caller-named program.
pub fn caller_named(path: &Path, pass: &[&str]) -> Result<Command> {
    if !path.is_absolute() {
        bail!(
            "{} is not an absolute path; a program named by the caller is run by its absolute path only (nothing was run)",
            path.display()
        );
    }
    let mut c = Command::new(path);
    c.env_clear();
    pass_env(&mut c, pass);
    Ok(c)
}

/// The one by-name lookup in cake: `name` (a bare file name, no `/`) found as an executable
/// regular file in an absolute directory of the caller's `PATH`, and returned as an absolute
/// path, to be run through [`caller_named`]. It is for the caller's own tool (`cargo`, which the
/// caller's toolchain provides) and nothing on cake's signed or landing paths reaches it: `cake
/// land` and the sealed git, gh and ssh use the baked paths above only.
pub fn caller_named_on_path(name: &str) -> Result<PathBuf> {
    if name.is_empty() || name.contains('/') || name == "." || name == ".." {
        bail!("{name:?} is not a bare program name");
    }
    use std::os::unix::fs::PermissionsExt;
    let path = std::env::var_os("PATH").unwrap_or_default();
    for d in std::env::split_paths(&path) {
        if !d.is_absolute() {
            continue;
        }
        let p = d.join(name);
        if let Ok(m) = std::fs::metadata(&p)
            && m.is_file()
            && m.permissions().mode() & 0o111 != 0
        {
            return Ok(p);
        }
    }
    bail!("{name} is not on the PATH (nothing was run)")
}

/// A program the caller named in a flag or a config line: an absolute path is run as given, a
/// bare name is found once through [`caller_named_on_path`], and a relative path (`./x`, `a/b`)
/// is refused. Then [`caller_named`] with `pass`; the caller's site names the list.
pub fn caller_program(program: &str, pass: &[&str]) -> Result<Command> {
    let p = Path::new(program);
    if p.is_absolute() {
        caller_named(p, pass)
    } else if program.contains('/') {
        caller_named(p, pass) // refused, naming it
    } else {
        caller_named(&caller_named_on_path(program)?, pass)
    }
}

/// chitin by the name the caller or a test gave it, for a test build only. `test_build` is the
/// calling crate's own mode (`cfg!(any(test, feature = "test-signers"))` or the like), a
/// parameter so each gate is testable. A build that is not a test has no pinned chitin yet
/// (chitin#273), so it refuses here, before any process starts.
pub fn chitin_for_tests(program: impl AsRef<std::ffi::OsStr>, test_build: bool) -> Result<Command> {
    if !test_build {
        bail!("this needs pinned chitin, and this build has none compiled in; nothing was run");
    }
    Ok(Command::new(program))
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

/// Settings every sealed git carries as command-scope configuration ([`git_env`]): a fetch, pull,
/// clone, checkout, reset, merge, rebase or push recurses into no submodule. A submodule's
/// repository and configuration (`.git/modules/*`, the `.gitmodules` of fetched commits) are
/// outside the repository cake checked.
pub const NO_SUBMODULE_RECURSION: [(&str, &str); 3] = [
    ("submodule.recurse", "false"),
    ("fetch.recurseSubmodules", "false"),
    ("push.recurseSubmodules", "no"),
];

/// A sealed git's: [`base_env`], no system and no global configuration (the repository's own is
/// the only one read), no prompt, no replacement objects.
///
/// A test build (cake-core's own tests, or feature `test-tools`) then lets the test's own
/// `HOME`, `GIT_CONFIG_GLOBAL` and author and committer variables through, when set: the tests
/// name their identity and signing key that way, and a CI runner's account has neither. A build
/// that is not a test reads no variable here.
pub fn git_env(home: &Path) -> Vec<(String, OsString)> {
    let mut e = base_env(home);
    for (k, v) in [
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ("GIT_TERMINAL_PROMPT", "0"),
        ("GIT_NO_REPLACE_OBJECTS", "1"),
        // no system attributes file, and no graft file (a repository's `info/grafts` is refused
        // outright on the land and restack paths: `git_guard`)
        ("GIT_ATTR_NOSYSTEM", "1"),
        ("GIT_GRAFT_FILE", "/dev/null"),
    ] {
        e.push((k.to_string(), OsString::from(v)));
    }
    // [`NO_SUBMODULE_RECURSION`] as command-scope configuration (`GIT_CONFIG_COUNT`, read like
    // `-c`, over the repository's own file): no git cake runs, on any path, recurses into a
    // submodule, whatever the repository or a fetched `.gitmodules` says
    e.push((
        "GIT_CONFIG_COUNT".to_string(),
        OsString::from(NO_SUBMODULE_RECURSION.len().to_string()),
    ));
    for (i, (k, v)) in NO_SUBMODULE_RECURSION.iter().enumerate() {
        e.push((format!("GIT_CONFIG_KEY_{i}"), OsString::from(*k)));
        e.push((format!("GIT_CONFIG_VALUE_{i}"), OsString::from(*v)));
    }
    #[cfg(any(test, feature = "test-tools"))]
    for k in [
        "HOME",
        "GIT_CONFIG_GLOBAL",
        "GIT_AUTHOR_NAME",
        "GIT_AUTHOR_EMAIL",
        "GIT_AUTHOR_DATE",
        "GIT_COMMITTER_NAME",
        "GIT_COMMITTER_EMAIL",
        "GIT_COMMITTER_DATE",
    ] {
        if let Some(v) = std::env::var_os(k).filter(|v| !v.is_empty()) {
            e.retain(|(n, _)| n != k);
            e.push((k.to_string(), v));
        }
    }
    e
}

/// The pinned git, sealed: the caller's environment cleared, then [`git_env`] alone.
pub fn sealed_git(home: &Path) -> Result<Command> {
    let mut c = git_command()?;
    c.env_clear().envs(git_env(home));
    Ok(c)
}

/// A sealed gh's: [`base_env`], the host pinned to github.com, no prompt, no update notice. No
/// token variable is in it: gh then uses the account's own login, or a caller that holds a token
/// adds `GH_TOKEN` itself.
pub fn gh_env(home: &Path) -> Vec<(String, OsString)> {
    let mut e = base_env(home);
    for (k, v) in [
        ("GH_HOST", "github.com"),
        ("GH_PROMPT_DISABLED", "1"),
        ("GH_NO_UPDATE_NOTIFIER", "1"),
    ] {
        e.push((k.to_string(), OsString::from(v)));
    }
    e
}

/// The pinned gh, sealed: the caller's environment cleared, then [`gh_env`] alone. No lookup of
/// gh by name in any build; a test build finds its stand-in as [`gh`] says.
pub fn sealed_gh(home: &Path) -> Result<Command> {
    let mut c = Command::new(gh()?);
    c.env_clear().envs(gh_env(home));
    Ok(c)
}

/// [`sealed_gh`] for a caller that was handed the gh program as a path (`cake-gh`'s client takes
/// it as a parameter). In a release build (neither `test` nor the `test-tools` feature) the path
/// must be the pinned [`gh`] one, or this refuses; a test build lets a test name its stand-in.
pub fn sealed_gh_at(gh_path: &Path, home: &Path) -> Result<Command> {
    #[cfg(not(any(test, feature = "test-tools")))]
    {
        let pinned = gh()?;
        if gh_path != pinned {
            bail!(
                "gh: {} is not the pinned {}; the sealed gh runs by its pinned path only",
                gh_path.display(),
                pinned.display()
            );
        }
    }
    let mut c = Command::new(gh_path);
    c.env_clear().envs(gh_env(home));
    Ok(c)
}

/// The ssh-keygen the signature check runs, as a bare [`Command`] (the caller seals its
/// environment). In a release build `program` must be [`crate::signed_by::ssh_keygen`], the one
/// exact path, or this refuses; a test build lets a test name a stand-in.
pub fn ssh_keygen_command(program: &Path) -> Result<Command> {
    #[cfg(not(any(test, feature = "test-tools")))]
    if program != Path::new(crate::signed_by::ssh_keygen()) {
        bail!(
            "ssh-keygen: {} is not {}; the signature check runs that one path only",
            program.display(),
            crate::signed_by::ssh_keygen()
        );
    }
    Ok(Command::new(program))
}

/// The home directory of the account cake runs as, from the password database (`getpwuid_r`),
/// never `$HOME`.
pub fn account_home() -> Result<PathBuf> {
    use std::ffi::{CStr, OsStr};
    use std::os::unix::ffi::OsStrExt;
    let uid = unsafe { libc::getuid() };
    let mut pw: libc::passwd = unsafe { std::mem::zeroed() };
    let mut buf = vec![0 as libc::c_char; 16 * 1024];
    let mut found: *mut libc::passwd = std::ptr::null_mut();
    let rc = unsafe { libc::getpwuid_r(uid, &mut pw, buf.as_mut_ptr(), buf.len(), &mut found) };
    if rc != 0 || found.is_null() || pw.pw_dir.is_null() {
        bail!("the password database has no entry for uid {uid}");
    }
    Ok(PathBuf::from(OsStr::from_bytes(
        unsafe { CStr::from_ptr(pw.pw_dir) }.to_bytes(),
    )))
}

/// One setting of the user's own (`user.signingkey`, `user.name`, `user.email`), read alone by
/// the sealed git in `repo` with only `GIT_CONFIG_GLOBAL` lifted, so `<home>/.gitconfig`,
/// `<home>/.config/git/config` and the repository's own configuration are read, the
/// repository's winning, as git itself would pick it. `None` when it is not set. The value is
/// handed back for `-c <key>=<value>`; the call it goes to reads no global configuration.
pub fn user_setting(repo: &Path, home: &Path, key: &str) -> Result<Option<String>> {
    let mut c = sealed_git(home)?;
    #[cfg(not(any(test, feature = "test-tools")))]
    c.env_remove("GIT_CONFIG_GLOBAL");
    let o = c
        .args(crate::git_guard::args(crate::git_guard::Reach::Https)?)
        .arg("-C")
        .arg(repo)
        .args(["config", "--get", key])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| anyhow!("run git config --get {key}: {e}"))?;
    match o.status.code() {
        Some(0) => {}
        // git config --get: 1 is "not set"; anything else is an error, never "not set"
        Some(1) => return Ok(None),
        _ => bail!(
            "git config --get {key}: {}",
            crate::seal::redact(String::from_utf8_lossy(&o.stderr).trim())
        ),
    }
    let v = String::from_utf8(o.stdout).map_err(|_| anyhow!("{key} is not text"))?;
    let v = v.strip_suffix('\n').unwrap_or(&v);
    if v.is_empty() {
        return Ok(None);
    }
    if v.chars().any(char::is_control) || v.len() > 4096 {
        bail!("{key} holds a control character or is too long");
    }
    Ok(Some(v.to_string()))
}

/// The user's own `user.name` and `user.email` (those that are set) as `-c` options, for a commit
/// made by a sealed git, which reads no global configuration. The account is [`account_home`].
pub fn account_identity_args(repo: &Path) -> Result<Vec<String>> {
    let home = account_home()?;
    let mut out = vec![];
    for key in ["user.name", "user.email"] {
        if let Some(v) = user_setting(repo, &home, key)? {
            out.extend(["-c".to_string(), format!("{key}={v}")]);
        }
    }
    Ok(out)
}

/// The pinned git, sealed under the account's own home ([`account_home`]).
pub fn account_git() -> Result<Command> {
    sealed_git(&account_home()?)
}

/// What a signing `git commit-tree -S` takes from outside the repository, as `-c` options: the
/// user's own `user.signingkey` (required) and, when set, `user.name` and `user.email`. Nothing
/// else of the global configuration is used.
pub fn signing_identity_args(repo: &Path, home: &Path) -> Result<Vec<String>> {
    let mut out = vec![];
    for key in ["user.name", "user.email", "user.signingkey"] {
        match user_setting(repo, home, key)? {
            Some(v) => out.extend(["-c".to_string(), format!("{key}={v}")]),
            None if key == "user.signingkey" => {
                bail!("git names no signing key (user.signingkey); nothing was signed")
            }
            None => {}
        }
    }
    Ok(out)
}

/// git's one credential helper for github.com, as `-c` options: the inherited helper list is
/// emptied, then the pinned gh alone (`gh auth git-credential`). (The store path holds no
/// whitespace or quote: [`check`].)
pub fn credential_args() -> Result<Vec<String>> {
    let gh = gh()?;
    let gh = gh.to_string_lossy();
    if gh.contains('\'') {
        bail!("{gh}: a path with a quote in it is not used as git's credential helper");
    }
    Ok(vec![
        "-c".to_string(),
        "credential.helper=".to_string(),
        "-c".to_string(),
        format!("credential.https://github.com.helper=!'{gh}' auth git-credential"),
    ])
}

/// The caller's ssh agent socket, for the one call that needs it (a signing or a transport).
pub fn ssh_auth_sock() -> Option<(&'static str, OsString)> {
    std::env::var_os("SSH_AUTH_SOCK")
        .filter(|v| !v.is_empty())
        .map(|v| ("SSH_AUTH_SOCK", v))
}

/// A sealed git that may reach a remote: [`sealed_git`], the pinned gh as its one credential
/// helper, the pinned ssh as `GIT_SSH_COMMAND`, and the agent socket.
pub fn transport_git(home: &Path) -> Result<Command> {
    let mut c = sealed_git(home)?;
    c.args(credential_args()?)
        .env("GIT_SSH_COMMAND", git_ssh_command("")?);
    if let Some((k, v)) = ssh_auth_sock() {
        c.env(k, v);
    }
    Ok(c)
}

/// The account's [`transport_git`]: the one git a caller that reaches a remote asks for, by name.
/// A caller that does not reach one asks for [`account_git`]; no word of the arguments decides.
pub fn account_transport_git() -> Result<Command> {
    transport_git(&account_home()?)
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
    fn a_sealed_gh_gets_the_base_environment_the_host_and_no_token_or_prompt() {
        let e = gh_env(Path::new("/home/x"));
        let keys: Vec<&str> = e.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(
            keys,
            [
                "HOME",
                "PATH",
                "LANG",
                "LC_ALL",
                "GH_HOST",
                "GH_PROMPT_DISABLED",
                "GH_NO_UPDATE_NOTIFIER"
            ]
        );
        let host = e.iter().find(|(k, _)| k == "GH_HOST").unwrap();
        assert_eq!(host.1, OsString::from("github.com"));
    }

    #[test]
    fn a_link_that_leaves_the_store_is_refused() {
        let (_d, s, _) = store();
        let e = refused(Some(&format!("{}/x-git/bin/out", s.display())), &s);
        assert!(e.contains("CAKE_GIT_BIN") && e.contains("links to"), "{e}");
    }

    fn envs_of(c: &Command) -> Vec<(String, Option<String>)> {
        let mut v: Vec<_> = c
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect();
        v.sort();
        v
    }

    #[test]
    fn caller_named_refuses_a_relative_path() {
        for p in ["cargo", "./run.sh", "bin/x"] {
            let e = caller_named(Path::new(p), &[]).unwrap_err().to_string();
            assert!(e.contains(p) && e.contains("absolute"), "{e}");
        }
    }

    #[test]
    fn caller_named_passes_only_the_listed_variables() {
        // SAFETY: the variable names are unique to this test.
        unsafe {
            std::env::set_var("CAKE_TEST_PASS_ME", "1");
            std::env::set_var("CAKE_TEST_NOT_ME", "2");
        }
        let c = caller_named(Path::new("/bin/true"), &["CAKE_TEST_PASS_ME", "CAKE_TEST_UNSET"]).unwrap();
        assert_eq!(
            envs_of(&c),
            [("CAKE_TEST_PASS_ME".to_string(), Some("1".to_string()))]
        );
    }

    #[test]
    fn cake_self_passes_only_the_listed_variables() {
        // SAFETY: the variable name is unique to this test.
        unsafe { std::env::set_var("CAKE_TEST_SELF_PASS", "x") };
        let c = cake_self(&["CAKE_TEST_SELF_PASS"]).unwrap();
        assert_eq!(
            envs_of(&c),
            [("CAKE_TEST_SELF_PASS".to_string(), Some("x".to_string()))]
        );
    }

    #[test]
    fn caller_named_on_path_gives_an_absolute_path_or_refuses() {
        assert!(caller_named_on_path("sh").unwrap().is_absolute());
        assert!(caller_named_on_path("a/b").is_err());
        assert!(caller_named_on_path("cake-no-such-program-xyz").is_err());
    }

    #[test]
    fn the_chitin_gate_refuses_in_a_release_build() {
        let e = chitin_for_tests("chitin", false).unwrap_err().to_string();
        assert!(e.contains("needs pinned chitin"), "{e}");
        assert!(chitin_for_tests("chitin", true).is_ok());
    }

    #[test]
    fn the_system_tools_are_sealed_to_the_tool_env() {
        let c = sealed_tar().unwrap();
        let names: Vec<_> = envs_of(&c).into_iter().map(|(k, _)| k).collect();
        assert_eq!(names, ["LANG", "LC_ALL", "PATH"]);
    }
}
