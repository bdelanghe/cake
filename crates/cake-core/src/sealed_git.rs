//! Sealed git: the programs a signed act runs, with nothing from the caller's environment or
//! git configuration deciding what runs or where it goes.
//!
//! A sign authorises one exact effect. If `PATH`, `GIT_SSH_COMMAND`, a `url.<base>.insteadOf`
//! rewrite or a hook could choose the program or the destination, the sign would authorise
//! whatever they chose. So, for every child this module starts:
//! - the program is an absolute path its caller resolved once from a fixed source, never a
//!   `PATH` lookup ([`Sealed::new`] refuses a relative one);
//! - the environment is cleared and holds exactly [`ENV`]: a fixed `PATH`, the account's `HOME`,
//!   `LANG`/`LC_ALL=C`, no system or global git configuration, no terminal prompt, no replace
//!   objects and an explicit `GIT_SSH_COMMAND` (ssh by absolute path, `-F /dev/null`, batch);
//! - git runs with [`Sealed::overrides`] on its command line, which beat every configuration file;
//! - gh, for the GitHub API ([`Sealed::gh_api`]), is the credential helper's gh by the same path,
//!   with [`GH_ENV`] (github.com fixed) beside [`ENV`] and nothing else.
//!
//! What `-c` cannot reset is a key whose name varies (`url.<base>.insteadOf`,
//! `url.<base>.pushInsteadOf`, `remote.<name>.pushurl`, `credential.<url>.helper`,
//! `http.<url>.*`, `include.path`, `includeIf.<cond>.path`). Those are read only from
//! configuration files, so the network half (the `ls-remote` and the push) never runs in the
//! caller's repository: it runs in a [`Sandbox`], a bare repository cake makes for the one act,
//! whose configuration is git's defaults plus [`Sealed::overrides`], with no refs and no hooks,
//! that sees the caller's objects through `objects/info/alternates`. The caller's repository is
//! only read (`rev-parse`, `for-each-ref`), with the same environment and overrides; no program
//! is started by those reads.
//!
//! The push itself ([`Sandbox::create`]) is one create-only push of one full commit id to one
//! fully qualified branch ([`crate::trunk::create_push_args`]), and its result is read from
//! git's `--porcelain` status line for exactly that branch ([`porcelain`]): only `*` (a new ref)
//! says this push created it. `=` (already there at that commit) is someone else's push, and any
//! other flag, a missing line or a line for another ref is a failure. Nothing is taken from
//! git's exit status alone.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail, ensure};

/// The `PATH` every sealed child gets: the system's directories, nothing from the caller.
pub const PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

/// The names of the only environment variables a sealed child gets ([`Sealed::command`]).
pub const ENV: [&str; 11] = [
    "PATH",
    "HOME",
    "LANG",
    "LC_ALL",
    "GIT_CONFIG_NOSYSTEM",
    "GIT_CONFIG_SYSTEM",
    "GIT_CONFIG_GLOBAL",
    "GIT_TERMINAL_PROMPT",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_SSH_COMMAND",
    "GIT_ALLOW_PROTOCOL",
];

/// What the sealed gh ([`Sealed::gh_api`]) gets on top of [`ENV`], and nothing else: the host
/// fixed to github.com (the push goes there, so its reads and the pull request do too), no
/// prompt and no update check. gh's credential is the account's own: its hosts file under the
/// password-database `HOME` (`~/.config/gh`, since `GH_CONFIG_DIR` and `XDG_CONFIG_HOME` are
/// cleared) and, on macOS, the login keychain, which gh's keyring library reads by running
/// `/usr/bin/security` by absolute path (not yet measured under a cleared environment); the keychain belongs to the login session, not to any variable, so nothing more
/// is passed for it. `GH_TOKEN`, `GITHUB_TOKEN`, `GH_ENTERPRISE_TOKEN`, `GITHUB_ENTERPRISE_TOKEN`,
/// `GH_CONFIG_DIR` and the caller's `GH_HOST` are cleared with the rest.
pub const GH_ENV: [(&str, &str); 3] = [
    ("GH_HOST", "github.com"),
    ("GH_PROMPT_DISABLED", "1"),
    ("GH_NO_UPDATE_NOTIFIER", "1"),
];

/// The programs and the home a signed act runs with.
#[derive(Debug, Clone)]
pub struct Sealed {
    git: PathBuf,
    ssh: PathBuf,
    home: PathBuf,
    /// gh, run as git's credential helper (`gh auth git-credential`) for an https remote; the
    /// same credential `cake pr open` pushes with today (the account's git configuration names
    /// it for https://github.com), now named here instead of read from that configuration. The
    /// same program, by the same path, is the one [`Sealed::gh_api`] runs
    credential: Option<PathBuf>,
}

/// `p` quoted for the shell git runs `GIT_SSH_COMMAND` and a `!` credential helper with.
fn quoted(p: &Path) -> String {
    format!("'{}'", p.to_string_lossy().replace('\'', "'\\''"))
}

/// The one scheme git may use for `url`: `https` for an https URL, `file` for an absolute local
/// path or a `file://` URL. Anything else (ssh, git, ext, a remote helper `<x>::`) is refused.
fn scheme(url: &str) -> Result<&'static str> {
    if url.starts_with("https://") && !url.contains("::") {
        Ok("https")
    } else if (url.starts_with('/') || url.starts_with("file:///")) && !url.contains("::") {
        Ok("file")
    } else {
        bail!("{url:?} is neither an https URL nor an absolute local path; nothing was sent")
    }
}

impl Sealed {
    /// Every program by absolute path, the home absolute too.
    pub fn new(git: PathBuf, ssh: PathBuf, home: PathBuf, credential: Option<PathBuf>) -> Result<Sealed> {
        for (what, p) in [("git", &git), ("ssh", &ssh), ("home", &home)]
            .into_iter()
            .chain(credential.as_ref().map(|c| ("the credential helper", c)))
        {
            ensure!(p.is_absolute(), "{what} {} is not an absolute path", p.display());
        }
        Ok(Sealed { git, ssh, home, credential })
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    /// ssh by absolute path, reading no configuration file and asking nothing.
    pub fn ssh_command(&self) -> String {
        format!("{} -F /dev/null -o BatchMode=yes", quoted(&self.ssh))
    }

    /// `program` with a cleared environment holding exactly [`ENV`], stdin closed and the home
    /// as its working directory. `GIT_ALLOW_PROTOCOL` is empty (no transport) until
    /// [`Sealed::git_to`] names the one a remote needs.
    pub fn command(&self, program: &Path) -> Command {
        let mut c = Command::new(program);
        c.env_clear()
            .env("PATH", PATH)
            .env("HOME", &self.home)
            .env("LANG", "C")
            .env("LC_ALL", "C")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .env("GIT_SSH_COMMAND", self.ssh_command())
            .env("GIT_ALLOW_PROTOCOL", "")
            .current_dir(&self.home)
            .stdin(Stdio::null());
        c
    }

    /// gh, sealed, for `gh api`: [`Sealed::command`] of the one gh this was made with (the
    /// credential helper's path, never a `PATH` lookup and never a caller's choice) plus exactly
    /// [`GH_ENV`]. The caller adds the `api` arguments, `--hostname github.com` among them.
    pub fn gh_api(&self) -> Result<Command> {
        let Some(gh) = &self.credential else {
            bail!("no gh was named for this signed act, so no GitHub request is sent");
        };
        let mut c = self.command(gh);
        for (k, v) in GH_ENV {
            c.env(k, v);
        }
        Ok(c)
    }

    /// The `-c` pairs every sealed git runs with. Each one resets a key a configuration file
    /// could set to start a program, add a header or a credential, or send the act elsewhere:
    /// hooks, fsmonitor, askpass, alternate-refs commands, credential helpers (emptied, then
    /// [`Sealed`]'s own), extra headers, proxy, cookies, DNS overrides, TLS verification, signed
    /// pushes and push options, submodules, tags, automatic gc and maintenance, ssh's command
    /// and variant, and every transport (`protocol.allow=never`, then the one `scheme` allows).
    pub fn overrides(&self, scheme: Option<&str>) -> Vec<String> {
        let mut kv: Vec<String> = [
            "core.hooksPath=/dev/null",
            "core.fsmonitor=false",
            "core.askPass=",
            "core.alternateRefsCommand=",
            "core.alternateRefsPrefixes=",
            "core.gitProxy=",
            "credential.helper=",
            "http.extraHeader=",
            "http.https://github.com/.extraheader=",
            "http.proxy=",
            "http.cookieFile=",
            "http.curloptResolve=",
            "http.sslVerify=true",
            "protocol.allow=never",
            "push.gpgSign=false",
            "push.pushOption=",
            "push.recurseSubmodules=no",
            "push.followTags=false",
            "submodule.recurse=false",
            "gc.auto=0",
            "maintenance.auto=false",
            "ssh.variant=ssh",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        kv.push(format!("core.sshCommand={}", self.ssh_command()));
        if let Some(s) = scheme {
            kv.push(format!("protocol.{s}.allow=always"));
        }
        if let Some(gh) = &self.credential {
            kv.push(format!("credential.helper=!{} auth git-credential", quoted(gh)));
        }
        kv.into_iter().flat_map(|v| ["-c".to_string(), v]).collect()
    }

    /// git, sealed, reading the repository at `repo`; no transport is allowed.
    pub fn git(&self, repo: &Path) -> Command {
        let mut c = self.command(&self.git);
        c.args(self.overrides(None)).arg("-C").arg(repo);
        c
    }

    /// git's trimmed stdout for `args` in `repo`, or the error git gave.
    fn read(&self, repo: &Path, args: &[&str]) -> Result<String> {
        output(self.git(repo).args(args), args)
    }

    /// `spec` resolved in `repo` (`rev-parse --verify --quiet --end-of-options`), `None` when it
    /// names nothing.
    pub fn rev(&self, repo: &Path, spec: &str) -> Result<Option<String>> {
        let o = self
            .git(repo)
            .args(["rev-parse", "--verify", "--quiet", "--end-of-options", spec])
            .output()
            .context("run git rev-parse")?;
        if !o.status.success() {
            return Ok(None);
        }
        Ok(Some(String::from_utf8(o.stdout).context("git's answer is not UTF-8")?.trim().to_string()))
    }

    /// `commit` names a commit in `repo` by object id only: `commit^{commit}` gives exactly it,
    /// no ref (full or short name, or any name git would try first) is named like it, and no
    /// file in the git directory is.
    pub fn commit_only(&self, repo: &Path, commit: &str) -> Result<()> {
        ensure!(
            commit.len() == 40 && commit.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "{commit:?} is not a full lowercase commit id"
        );
        let dwim = [
            commit.to_string(),
            format!("refs/{commit}"),
            format!("refs/tags/{commit}"),
            format!("refs/heads/{commit}"),
            format!("refs/remotes/{commit}"),
            format!("refs/remotes/{commit}/HEAD"),
        ];
        for line in self.read(repo, &["for-each-ref", "--format=%(refname)%09%(refname:short)"])?.lines() {
            let (full, short) = line.split_once('\t').unwrap_or((line, ""));
            ensure!(
                full != commit && short != commit && !dwim.iter().any(|d| d == full),
                "the local ref {full} is named like the commit {commit}"
            );
        }
        let top = self.read(repo, &["rev-parse", "--path-format=absolute", "--git-path", commit])?;
        ensure!(
            !Path::new(&top).exists(),
            "{top} in the git directory is named like the commit {commit}"
        );
        let peeled = format!("{commit}^{{commit}}");
        let got = self.rev(repo, &peeled)?;
        ensure!(
            got.as_deref() == Some(commit),
            "{peeled} resolves to {}, not {commit}",
            got.as_deref().unwrap_or("nothing")
        );
        Ok(())
    }

    /// A [`Sandbox`] for `repo` that holds `commit`: a bare repository made inside `repo`'s git
    /// directory (not under `TMPDIR`), with no template, no refs and no hooks, whose objects are
    /// `repo`'s (`objects/info/alternates`). Removed when it is dropped.
    pub fn sandbox(&self, repo: &Path, commit: &str) -> Result<Sandbox> {
        let common = self.read(repo, &["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
        let objects = Path::new(&common).join("objects");
        ensure!(objects.is_dir(), "{} is not a directory", objects.display());
        let dir = tempfile::Builder::new()
            .prefix("cake-sealed-")
            .tempdir_in(&common)
            .with_context(|| format!("make a sealed repository in {common}"))?;
        let path = dir.path().to_path_buf();
        let mut init = self.command(&self.git);
        init.args(self.overrides(None))
            .args(["init", "-q", "--bare", "--template=", "--object-format=sha1", "--"])
            .arg(&path);
        output(&mut init, &["init"])?;
        std::fs::write(
            path.join("objects/info/alternates"),
            format!("{}\n", objects.display()),
        )
        .context("write the sealed repository's alternates")?;
        let sandbox = Sandbox {
            sealed: self.clone(),
            path,
            _dir: dir,
        };
        let peeled = format!("{commit}^{{commit}}");
        let got = sandbox.rev(&peeled)?;
        ensure!(
            got.as_deref() == Some(commit),
            "the sealed repository resolves {peeled} to {}, not {commit}",
            got.as_deref().unwrap_or("nothing")
        );
        Ok(sandbox)
    }
}

/// A command's trimmed stdout when it succeeded; its stderr in the error otherwise.
fn output(c: &mut Command, what: &[&str]) -> Result<String> {
    let o = c.output().with_context(|| format!("run git {}", what.join(" ")))?;
    ensure!(
        o.status.success(),
        "git {} finished with {}: {}",
        what.join(" "),
        o.status,
        String::from_utf8_lossy(&o.stderr).trim()
    );
    Ok(String::from_utf8(o.stdout).context("git's answer is not UTF-8")?.trim().to_string())
}

/// The bare repository the network half of a signed act runs in ([`Sealed::sandbox`]).
pub struct Sandbox {
    sealed: Sealed,
    path: PathBuf,
    _dir: tempfile::TempDir,
}

/// What git's porcelain status says about the one branch a create-only push named.
#[derive(Debug, PartialEq, Eq)]
pub enum Status {
    /// `*`: this push created the branch
    Created,
    /// `=`: the remote already held the branch at that commit, so someone else put it there
    UpToDate,
}

impl Sandbox {
    /// git, sealed, in the sandbox; with `url`, the one transport it needs is allowed.
    fn git_to(&self, url: Option<&str>) -> Result<Command> {
        let scheme = url.map(scheme).transpose()?;
        let mut c = self.sealed.command(&self.sealed.git);
        c.env("GIT_ALLOW_PROTOCOL", scheme.unwrap_or(""))
            .args(self.sealed.overrides(scheme))
            .arg("--git-dir")
            .arg(&self.path)
            .current_dir(&self.path);
        Ok(c)
    }

    fn rev(&self, spec: &str) -> Result<Option<String>> {
        let o = self
            .git_to(None)?
            .args(["rev-parse", "--verify", "--quiet", "--end-of-options", spec])
            .output()
            .context("run git rev-parse")?;
        if !o.status.success() {
            return Ok(None);
        }
        Ok(Some(String::from_utf8(o.stdout).context("git's answer is not UTF-8")?.trim().to_string()))
    }

    /// The commit `url` holds at exactly `reference` (`git ls-remote`), `None` when it is absent.
    pub fn remote_ref(&self, url: &str, reference: &str) -> Result<Option<String>> {
        ensure!(reference.starts_with("refs/"), "{reference} is not a full ref name");
        let listed = output(
            self.git_to(Some(url))?.args(["ls-remote", "--refs", "--", url, reference]),
            &["ls-remote", url, reference],
        )?;
        let held: Vec<&str> = listed
            .lines()
            .filter_map(|l| l.split_once('\t'))
            .filter(|(_, name)| *name == reference)
            .map(|(oid, _)| oid)
            .collect();
        match held[..] {
            [] => Ok(None),
            [oid] => Ok(Some(oid.to_owned())),
            _ => bail!("{url} lists {reference} more than once"),
        }
    }

    /// One create-only push of `commit` to `refs/heads/<branch>` on `url`
    /// ([`crate::trunk::create_push_args`], never to one of `trunks`), read from git's porcelain
    /// status ([`porcelain`]). `Ok(Created)` only when that line says `*` and git succeeded.
    pub fn create<S: AsRef<str>>(&self, url: &str, branch: &str, commit: &str, trunks: &[S]) -> Result<Status> {
        let args = crate::trunk::create_push_args("sealed git", url, branch, commit, trunks)?;
        let reference = format!("refs/heads/{}", branch.strip_prefix("refs/heads/").unwrap_or(branch));
        let o = self
            .git_to(Some(url))?
            .args(&args)
            .output()
            .context("run git")?;
        let stdout = String::from_utf8_lossy(&o.stdout);
        let said = || {
            format!(
                "git finished with {}: {} {}",
                o.status,
                stdout.trim(),
                String::from_utf8_lossy(&o.stderr).trim()
            )
        };
        match porcelain(&stdout, &reference, commit) {
            Ok(Status::Created) if o.status.success() => Ok(Status::Created),
            Ok(Status::Created) => bail!(
                "git's status line says it created {reference}, but git failed, so whether the remote holds it is not known ({})",
                said()
            ),
            Ok(Status::UpToDate) => Ok(Status::UpToDate),
            Err(why) => bail!("{why} ({})", said()),
        }
    }
}

/// The one porcelain status line of a push of `commit` to `reference` in `stdout` (`To <url>`
/// and `Done` aside): `*` is [`Status::Created`], `=` [`Status::UpToDate`]. Any other flag, no
/// line, a second line, or a line for another ref or another source is an error.
pub fn porcelain(stdout: &str, reference: &str, commit: &str) -> std::result::Result<Status, String> {
    let lines: Vec<&str> = stdout
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with("To ") && *l != "Done")
        .collect();
    let line = match lines[..] {
        [line] => line,
        _ => {
            return Err(format!(
                "git gave {} status lines, not exactly one for {reference}",
                lines.len()
            ));
        }
    };
    let mut fields = line.splitn(3, '\t');
    let (flag, refs) = (fields.next().unwrap_or(""), fields.next().unwrap_or(""));
    let Some((from, to)) = refs.split_once(':') else {
        return Err(format!("git's status line {line:?} names no ref"));
    };
    if to != reference || from != commit {
        return Err(format!(
            "git's status line {line:?} is for {from}:{to}, not {commit}:{reference}"
        ));
    }
    match flag {
        "*" => Ok(Status::Created),
        "=" => Ok(Status::UpToDate),
        _ => Err(format!("git did not create {reference}: {line:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const C: &str = "f4894fd7c95072518aa8a44d5a489a4d33b81536";
    const R: &str = "refs/heads/bump";

    #[test]
    fn only_a_star_line_for_exactly_the_branch_is_created() {
        let to = "To /x/remote.git\n";
        let ok = format!("{to}*\t{C}:{R}\t[new branch]\nDone\n");
        assert_eq!(porcelain(&ok, R, C), Ok(Status::Created));
        let same = format!("{to}=\t{C}:{R}\t[up to date]\nDone\n");
        assert_eq!(porcelain(&same, R, C), Ok(Status::UpToDate));
        for bad in [
            format!("{to}!\t{C}:{R}\t[rejected] (stale info)\n"),
            format!("{to}!\t{C}:{R}\t[remote rejected] (pre-receive hook declined)\n"),
            format!("{to}+\t{C}:{R}\tabc...def (forced update)\n"),
            format!("{to} \t{C}:{R}\tabc..def\nDone\n"),
            format!("{to}Done\n"),
            String::new(),
            format!("{to}*\t{C}:refs/heads/other\t[new branch]\nDone\n"),
            format!("{to}*\t{C}:{R}\t[new branch]\n*\t{C}:refs/tags/x\t[new tag]\nDone\n"),
            format!("{to}*\tHEAD:{R}\t[new branch]\nDone\n"),
            format!("{to}*\t{C}:{R}/x\t[new branch]\nDone\n"),
        ] {
            assert!(porcelain(&bad, R, C).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn only_https_and_absolute_paths_are_transports() {
        assert_eq!(scheme("https://github.com/o/r.git").unwrap(), "https");
        assert_eq!(scheme("/tmp/r.git").unwrap(), "file");
        for bad in [
            "git@github.com:o/r.git",
            "ssh://git@github.com/o/r.git",
            "ext::sh -c touch% /tmp/x",
            "git://github.com/o/r.git",
            "http://github.com/o/r.git",
            "relative/r.git",
            "fd::7",
        ] {
            assert!(scheme(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_relative_program_is_refused() {
        let abs = PathBuf::from("/usr/bin/git");
        assert!(Sealed::new("git".into(), abs.clone(), abs.clone(), None).is_err());
        assert!(Sealed::new(abs.clone(), abs.clone(), abs.clone(), Some("gh".into())).is_err());
        assert!(Sealed::new(abs.clone(), abs.clone(), abs, None).is_ok());
    }

    /// The child's whole environment is [`ENV`], whatever this process holds: checked with
    /// `/usr/bin/env`, which prints exactly what it was given.
    #[test]
    fn a_sealed_child_sees_only_the_allowlist() {
        let env = Path::new("/usr/bin/env");
        if !env.exists() {
            return;
        }
        let home = std::env::temp_dir();
        let s = Sealed::new("/usr/bin/git".into(), "/usr/bin/ssh".into(), home.clone(), None).unwrap();
        let o = s.command(env).output().unwrap();
        let text = String::from_utf8(o.stdout).unwrap();
        let mut names: Vec<&str> = text.lines().filter_map(|l| l.split_once('=')).map(|(k, _)| k).collect();
        names.sort();
        let mut want = ENV.to_vec();
        want.sort();
        assert_eq!(names, want, "{text}");
        assert!(text.contains(&format!("PATH={PATH}\n")), "{text}");
        assert!(text.contains("GIT_CONFIG_GLOBAL=/dev/null\n"), "{text}");
        assert!(text.contains("GIT_SSH_COMMAND='/usr/bin/ssh' -F /dev/null -o BatchMode=yes\n"), "{text}");
    }

    /// The sealed gh's whole environment is [`ENV`] plus [`GH_ENV`], with `GH_HOST` github.com,
    /// and it runs the one gh the [`Sealed`] was made with.
    #[test]
    fn the_sealed_gh_sees_only_the_allowlist_and_github_com() {
        let env = Path::new("/usr/bin/env");
        if !env.exists() {
            return;
        }
        let home = std::env::temp_dir();
        let none = Sealed::new("/usr/bin/git".into(), "/usr/bin/ssh".into(), home.clone(), None).unwrap();
        assert!(none.gh_api().is_err(), "no gh named, no request");
        let s = Sealed::new("/usr/bin/git".into(), "/usr/bin/ssh".into(), home, Some(env.into())).unwrap();
        let c = s.gh_api().unwrap();
        assert_eq!(c.get_program(), env.as_os_str());
        let o = s.gh_api().unwrap().output().unwrap();
        let text = String::from_utf8(o.stdout).unwrap();
        let mut names: Vec<&str> = text.lines().filter_map(|l| l.split_once('=')).map(|(k, _)| k).collect();
        names.sort();
        let mut want: Vec<&str> = ENV.iter().copied().chain(GH_ENV.iter().map(|(k, _)| *k)).collect();
        want.sort();
        assert_eq!(names, want, "{text}");
        assert!(text.contains("GH_HOST=github.com\n"), "{text}");
    }

    #[test]
    fn the_overrides_reset_every_fixed_key_and_allow_one_transport() {
        let s = Sealed::new(
            "/usr/bin/git".into(),
            "/usr/bin/ssh".into(),
            "/home/u".into(),
            Some("/nix/gh".into()),
        )
        .unwrap();
        let o = s.overrides(Some("https"));
        let kv: Vec<&str> = o.chunks(2).map(|p| {
            assert_eq!(p[0], "-c");
            p[1].as_str()
        }).collect();
        for want in [
            "core.hooksPath=/dev/null",
            "core.fsmonitor=false",
            "credential.helper=",
            "protocol.allow=never",
            "protocol.https.allow=always",
            "credential.helper=!'/nix/gh' auth git-credential",
            "core.sshCommand='/usr/bin/ssh' -F /dev/null -o BatchMode=yes",
        ] {
            assert!(kv.contains(&want), "{want}: {kv:?}");
        }
        // the helper reset comes before cake's own helper
        let reset = kv.iter().position(|k| *k == "credential.helper=").unwrap();
        let own = kv.iter().position(|k| k.starts_with("credential.helper=!")).unwrap();
        assert!(reset < own);
        assert!(!s.overrides(None).iter().any(|k| k.starts_with("protocol.https")));
    }
}
