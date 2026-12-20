//! The one place a commit cake is about to send is made, held and named: a fresh bare repository
//! that cake alone made, with nothing in it but what cake put there.
//!
//! git resolves `<sha>:refs/heads/b` by looking for a ref named `<sha>` first (a local
//! `refs/heads/<sha>` wins over the object). A state clone is a repository other things write to,
//! so a branch named with the full id of the signed commit, pointing at an unsigned one, makes
//! `git push <sha>:refs/heads/b` send the unsigned commit. So the commit is not pushed from the
//! state clone, or from any repository a caller names:
//!
//! 1. [`Scratch::new`] makes the repository in a `0700` directory cake owns, under
//!    `<account home>/.cache/cake/seal` (never under `--state`, `TMPDIR` or anything else the
//!    caller picks; each directory on the way is checked: [`seal_root`]), with `git init --bare`
//!    of the pinned git. Its configuration is
//!    the file `init` wrote and nothing else: no remote, no `pushurl`, no `pushInsteadOf`, no hooks
//!    path and no signing helper. Every call also carries [`git_guard::args`] (no hooks, no
//!    fsmonitor, no signing key command, the pinned ssh, only the transports it needs), whatever
//!    the file says, and a repository objects come from or go back to is checked first
//!    ([`git_guard::check_caller_repo`]).
//! 2. Objects come in by full object id ([`Scratch::bring`]), never by name, from the state clone.
//! 3. The commit is either made here ([`Scratch::sign`], `commit-tree -S`, the message file in the
//!    scratch directory) or adopted ([`Scratch::adopt`]: fetched by id and rehashed with
//!    [`signed_by::raw`]). Either way it ends as `refs/cake/out`, set from the all-zero id (so it
//!    was absent) and read back, and it is the only ref in the repository.
//! 4. The result is a [`SealedRepo`]: the only value [`crate::trunk::push_args`] and
//!    [`crate::trunk::commit_push_args`] take, and only this module can make one.
//! 5. After the push, [`SealedRepo::confirm`] asks the remote what the branch is now, and anything
//!    but the commit is a refusal.
//!
//! The scratch repository cannot be fed a different object under the commit's name: the objects
//! that come in are read back by [`signed_by::raw`], which hashes the bytes it read again and
//! refuses them unless they hash to the id asked for, and the `refs/cake/out` that is pushed is the
//! one name in a repository that has no other.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

use crate::git_guard::{self, Reach};
use crate::{pinned_tools, signed_by};

/// The one ref of a scratch repository, and the source of the push.
pub const OUT_REF: &str = "refs/cake/out";

/// An id that no object has: `update-ref <ref> <new> <ZERO>` makes the ref only if it is absent.
const ZERO: &str = "0000000000000000000000000000000000000000";

/// The options every git call here carries, over whatever the repository's file says
/// ([`git_guard::args`]): `reach` names the transports the call may use.
fn harden(c: &mut Command, reach: Reach) -> Result<()> {
    c.args(git_guard::args(reach)?);
    Ok(())
}

/// A full object id: forty lowercase hex digits.
pub fn is_full_id(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn full_id(what: &str, s: &str) -> Result<()> {
    if !is_full_id(s) {
        bail!("{what} `{}` is not a full object id", redact(s));
    }
    Ok(())
}

/// `text` without the userinfo of any URL in it (`https://user:secret@host/x` becomes
/// `https://host/x`): for every URL or git's stderr cake prints.
pub fn redact(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find("://") {
        let (head, tail) = rest.split_at(i + 3);
        out.push_str(head);
        let end = tail
            .find(|c: char| {
                c.is_whitespace() || matches!(c, '/' | '?' | '#' | '\'' | '"' | '<' | '>')
            })
            .unwrap_or(tail.len());
        let (authority, after) = tail.split_at(end);
        match authority.rfind('@') {
            Some(at) => out.push_str(&authority[at + 1..]),
            None => out.push_str(authority),
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

/// A value from outside cake (a URL, a remote, a host, git's or gh's or GitHub's words, a value
/// the caller gave), held as its [`redact`]ed text only: the raw text is not kept, so neither its
/// `Display`, its `Debug`, its `Serialize` nor any accessor can show it. Every stop, persisted
/// reason and printed line on the land and plan paths carries one, or passes through a sink that
/// makes one ([`emit`], [`redact_json`], [`RedactingWriter`]).
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Redacted(String);

impl Redacted {
    /// `raw`, displayed, then [`redact`]ed; only that is kept.
    pub fn new(raw: impl std::fmt::Display) -> Redacted {
        Redacted(redact(&raw.to_string()))
    }

    /// The redacted text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<String> for Redacted {
    fn from(raw: String) -> Redacted {
        Redacted(redact(&raw))
    }
}

impl From<&str> for Redacted {
    fn from(raw: &str) -> Redacted {
        Redacted(redact(raw))
    }
}

impl std::ops::Deref for Redacted {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for Redacted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::fmt::Debug for Redacted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&self.0, f)
    }
}

impl serde::Serialize for Redacted {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(&self.0)
    }
}

/// Every string of `v` (object keys too) [`redact`]ed, in place: what a persisted record or a
/// JSON line passes through before it is written.
pub fn redact_json(v: &mut serde_json::Value) {
    match v {
        serde_json::Value::String(s) => *s = redact(s),
        serde_json::Value::Array(a) => a.iter_mut().for_each(redact_json),
        serde_json::Value::Object(o) => {
            let old = std::mem::take(o);
            for (k, mut x) in old {
                redact_json(&mut x);
                o.insert(redact(&k), x);
            }
        }
        _ => {}
    }
}

/// [`redact_json`] of a copy.
pub fn redacted_json(v: &serde_json::Value) -> serde_json::Value {
    let mut v = v.clone();
    redact_json(&mut v);
    v
}

/// Where [`emit`] writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sink {
    Stdout,
    Stderr,
}

/// The one printer of cake's own lines: `args` formatted, [`redact`]ed, then written to `sink`
/// (and a newline when `newline`). The `redacted_*print*` macros are its only callers; a write
/// that fails (a closed pipe) is dropped, never a panic.
pub fn emit(sink: Sink, newline: bool, args: std::fmt::Arguments<'_>) {
    use std::io::Write;
    let mut text = redact(&args.to_string());
    if newline {
        text.push('\n');
    }
    let _ = match sink {
        Sink::Stdout => {
            let mut o = std::io::stdout().lock();
            o.write_all(text.as_bytes()).and_then(|()| o.flush())
        }
        Sink::Stderr => std::io::stderr().lock().write_all(text.as_bytes()),
    };
}

/// A child cake runs to its end, its output relayed: stdout and stderr captured (never inherited
/// from cake's terminal), then each written through [`emit`], [`redact`]ed, to cake's own stdout
/// and stderr; the child's exit status is returned. A child that would print to cake's terminal is
/// run here (`tests/seal_scan.rs` holds every `.status()` and `.spawn()` to it or to a named
/// site), so a URL's userinfo the child prints (git's `fatal: unable to access
/// 'https://user:token@host/…'`) never reaches the terminal as it was.
pub fn status_redacted(cmd: &mut Command) -> std::io::Result<std::process::ExitStatus> {
    let o = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).output()?;
    if !o.stdout.is_empty() {
        emit(Sink::Stdout, false, format_args!("{}", String::from_utf8_lossy(&o.stdout)));
    }
    if !o.stderr.is_empty() {
        emit(Sink::Stderr, false, format_args!("{}", String::from_utf8_lossy(&o.stderr)));
    }
    Ok(o.status)
}

/// `println!`, through `seal::emit`: the line is `seal::redact`ed.
#[macro_export]
macro_rules! redacted_println {
    () => { $crate::seal::emit($crate::seal::Sink::Stdout, true, format_args!("")) };
    ($($t:tt)*) => { $crate::seal::emit($crate::seal::Sink::Stdout, true, format_args!($($t)*)) };
}

/// `print!`, through `seal::emit`: the text is `seal::redact`ed.
#[macro_export]
macro_rules! redacted_print {
    ($($t:tt)*) => { $crate::seal::emit($crate::seal::Sink::Stdout, false, format_args!($($t)*)) };
}

/// `eprintln!`, through `seal::emit`: the line is `seal::redact`ed.
#[macro_export]
macro_rules! redacted_eprintln {
    () => { $crate::seal::emit($crate::seal::Sink::Stderr, true, format_args!("")) };
    ($($t:tt)*) => { $crate::seal::emit($crate::seal::Sink::Stderr, true, format_args!($($t)*)) };
}

/// `eprint!`, through `seal::emit`: the text is `seal::redact`ed.
#[macro_export]
macro_rules! redacted_eprint {
    ($($t:tt)*) => { $crate::seal::emit($crate::seal::Sink::Stderr, false, format_args!($($t)*)) };
}

/// A writer that [`redact`]s what passes through it, a line at a time (a URL is never cut in two:
/// text is held until its newline, or until [`std::io::Write::flush`] or the drop). For a callee
/// that takes a `Write` to report on (`cake_sign::obtain`'s progress).
pub struct RedactingWriter<W: std::io::Write> {
    inner: W,
    held: Vec<u8>,
}

impl<W: std::io::Write> RedactingWriter<W> {
    pub fn new(inner: W) -> Self {
        RedactingWriter { inner, held: Vec::new() }
    }

    fn put(&mut self, upto: usize) -> std::io::Result<()> {
        let rest = self.held.split_off(upto);
        let line = std::mem::replace(&mut self.held, rest);
        self.inner.write_all(redact(&String::from_utf8_lossy(&line)).as_bytes())
    }
}

impl<W: std::io::Write> std::io::Write for RedactingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.held.extend_from_slice(buf);
        while let Some(i) = self.held.iter().position(|b| *b == b'\n') {
            self.put(i + 1)?;
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if !self.held.is_empty() {
            let n = self.held.len();
            self.put(n)?;
        }
        self.inner.flush()
    }
}

impl<W: std::io::Write> Drop for RedactingWriter<W> {
    fn drop(&mut self) {
        let _ = std::io::Write::flush(self);
    }
}

/// The URL a branch of `gh_repo` (`owner/name`) is pushed to and read from: built from the repo
/// name alone, never from a remote name or from any repository's configuration.
///
/// A release build builds `https://github.com/<owner>/<name>.git` and nothing else. A test build
/// (cake-core's own tests, or feature `test-tools`) names a local path instead when
/// `CAKE_LAND_REMOTE` is set.
pub fn remote_url(gh_repo: &str) -> Result<String> {
    let ok = |s: &str| {
        !s.is_empty()
            && !s.starts_with('-')
            && s != "."
            && s != ".."
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    };
    match gh_repo.split_once('/') {
        Some((o, r)) if ok(o) && ok(r) => {}
        _ => bail!("`{}` is not an owner/name repository", redact(gh_repo)),
    }
    #[cfg(any(test, feature = "test-tools"))]
    if let Some(v) = std::env::var_os("CAKE_LAND_REMOTE").filter(|v| !v.is_empty()) {
        return v
            .into_string()
            .map_err(|_| anyhow::anyhow!("CAKE_LAND_REMOTE is not text"));
    }
    Ok(format!("https://github.com/{gh_repo}.git"))
}

/// Where scratch directories are made: `<account home>/.cache/cake/seal`. The account home is
/// the password database's ([`pinned_tools::account_home`]) in a release build; a test build
/// takes `home` as given. Each missing directory is made `0700`; then each, the home included,
/// is read with `symlink_metadata` and refused unless it is a directory (not a symbolic link),
/// owned by this account, and closed to other accounts: no group or other write bit on the home
/// and `.cache` (they are the account's own, often `0755`), no group or other bit at all on
/// `cake` and `seal`. Nothing the caller's environment names (`TMPDIR`, `XDG_CACHE_HOME`) is read.
pub fn seal_root(home: &Path) -> Result<PathBuf> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    #[cfg(not(any(test, feature = "test-tools")))]
    let account = pinned_tools::account_home()?;
    #[cfg(not(any(test, feature = "test-tools")))]
    let home: &Path = {
        let _ = home;
        &account
    };
    let uid = unsafe { libc::getuid() };
    let check = |p: &Path, closed: u32| -> Result<()> {
        let m = std::fs::symlink_metadata(p)
            .with_context(|| format!("read {}; no scratch directory was made", p.display()))?;
        if m.file_type().is_symlink() {
            bail!("{} is a symbolic link; no scratch directory is made under it", p.display());
        }
        if !m.is_dir() {
            bail!("{} is not a directory; no scratch directory is made under it", p.display());
        }
        if m.uid() != uid {
            bail!(
                "{} belongs to uid {}, not to this account ({uid}); no scratch directory is made under it",
                p.display(),
                m.uid()
            );
        }
        if m.mode() & closed != 0 {
            bail!(
                "{} is open to other accounts (mode {:o}); no scratch directory is made under it",
                p.display(),
                m.mode() & 0o7777
            );
        }
        Ok(())
    };
    check(home, 0o022)?;
    let mut dir = home.to_path_buf();
    for (name, closed) in [(".cache", 0o022), ("cake", 0o077), ("seal", 0o077)] {
        dir.push(name);
        match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => {
                return Err(e).with_context(|| format!("make {}", dir.display()));
            }
        }
        check(&dir, closed)?;
    }
    Ok(dir)
}

/// A bare repository cake made for one land, empty of everything but what cake puts in it.
#[derive(Debug)]
pub struct Scratch {
    /// the `0700` directory, removed with this value
    dir: tempfile::TempDir,
    repo: PathBuf,
    home: PathBuf,
}

impl Scratch {
    /// Make the repository: a `0700` directory of cake's own under [`seal_root`] (not the
    /// caller's `TMPDIR`, not `--state`), `git init --bare` of the pinned git in it.
    pub fn new(home: &Path) -> Result<Scratch> {
        let dir = tempfile::Builder::new()
            .prefix("cake-seal-")
            .tempdir_in(seal_root(home)?)
            .context("make the scratch directory")?;
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))
                .context("make the scratch directory private")?;
        }
        let repo = dir.path().join("repo.git");
        let s = Scratch {
            dir,
            repo,
            home: home.to_path_buf(),
        };
        let mut c = pinned_tools::sealed_git(home)?;
        harden(&mut c, Reach::Https)?;
        c.args(["init", "-q", "--bare"]).arg(&s.repo);
        run(c, "init the scratch repository")?;
        Ok(s)
    }

    /// The repository's path.
    pub fn repo(&self) -> &Path {
        &self.repo
    }

    /// The directory the scratch repository lives in (for files a call writes, such as a message).
    pub fn dir(&self) -> &Path {
        self.dir.path()
    }

    fn git(&self) -> Result<Command> {
        let mut c = pinned_tools::sealed_git(&self.home)?;
        harden(&mut c, Reach::Local)?;
        c.arg("-C").arg(&self.repo);
        Ok(c)
    }

    fn transport(&self) -> Result<Command> {
        let mut c = pinned_tools::transport_git(&self.home)?;
        harden(&mut c, Reach::Https)?;
        c.arg("-C").arg(&self.repo);
        Ok(c)
    }

    /// Bring objects in from `from` by full id (a tree and a parent, or a commit): each is asked
    /// for by its id and by nothing else, so no name in `from` can stand for it. Whatever comes is
    /// read again by whoever uses it ([`signed_by::raw`] rehashes).
    pub fn bring(&self, from: &Path, ids: &[&str]) -> Result<()> {
        for id in ids {
            full_id("object", id)?;
        }
        // the fetch starts git's upload-pack in `from`, which reads `from`'s own configuration
        git_guard::check_caller_repo(from, &self.home)?;
        let mut c = self.git()?;
        // `-c` reaches the upload-pack the fetch starts (GIT_CONFIG_PARAMETERS)
        c.args(["-c", "protocol.version=2", "-c", "uploadpack.allowAnySHA1InWant=true"])
            .args(git_guard::fetch(&["-q", "--no-tags", "--no-write-fetch-head", "--"]))
            .arg(from)
            .args(ids);
        run(c, "bring objects into the scratch repository by id")?;
        Ok(())
    }

    fn set_out(&self, commit: &str) -> Result<()> {
        let mut c = self.git()?;
        c.args(["update-ref", OUT_REF, commit, ZERO]);
        run(c, "set refs/cake/out")?;
        let mut c = self.git()?;
        c.args(["rev-parse", "--verify", &format!("{OUT_REF}^{{commit}}")]);
        let read = run(c, "read refs/cake/out back")?;
        if read.trim() != commit {
            bail!(
                "refs/cake/out reads back as {}, not as {commit}; nothing was sent",
                read.trim()
            );
        }
        Ok(())
    }

    /// Take commit `commit` of `from` (made elsewhere, such as through the API) into the
    /// repository: fetched by its full id, hashed again, and made `refs/cake/out`.
    pub fn adopt(self, from: &Path, commit: &str) -> Result<SealedRepo> {
        full_id("commit", commit)?;
        self.bring(from, &[commit])?;
        signed_by::raw(&self.repo, commit)
            .with_context(|| format!("the commit read for {commit} is not {commit}"))?;
        self.set_out(commit)?;
        Ok(SealedRepo {
            scratch: self,
            commit: commit.to_string(),
        })
    }

    /// Make the signed commit here: the tree and the parent come from `from` by id, the message
    /// file is written in the scratch directory, and `commit-tree -S` runs in the scratch
    /// repository (`signing_args` name the signing program; the user's name, email and signing key
    /// are read from `from`'s configuration and home).
    ///
    /// The commit is then verified by `verifier`, read from its rehashed bytes, and held to what
    /// was asked for: the tree, the one parent and the message bytes, exactly. `held` is called
    /// with the commit's parts and id for the caller's own checks; a refusal there leaves no
    /// `refs/cake/out`.
    #[allow(clippy::too_many_arguments)]
    pub fn sign(
        self,
        from: &Path,
        tree: &str,
        parent: &str,
        message: &[u8],
        signing_args: &[String],
        verifier: &signed_by::Verifier,
        held: impl FnOnce(&signed_by::Parts, &str) -> Result<()>,
    ) -> Result<SealedRepo> {
        full_id("tree", tree)?;
        full_id("parent", parent)?;
        self.bring(from, &[tree, parent])?;
        let file = self.dir.path().join("message.txt");
        std::fs::write(&file, message).context("write the commit message")?;
        let mut c = self.transport()?;
        c.args(signing_args)
            .args(pinned_tools::signing_identity_args(from, &self.home)?)
            .args(["commit-tree", "-S", "-p", parent, "-F"])
            .arg(&file)
            .arg(tree)
            .stdin(Stdio::inherit())
            .stdout(Stdio::piped())
            // captured, not passed through: what git or the signing program says can carry a URL
            // with its userinfo, and is printed redacted
            .stderr(Stdio::piped());
        let o = c.output().context("run git commit-tree -S")?;
        if !o.status.success() {
            bail!(
                "git commit-tree -S failed ({}): {}",
                o.status,
                redact(String::from_utf8_lossy(&o.stderr).trim())
            );
        }
        let sha = String::from_utf8_lossy(&o.stdout).trim().to_string();
        full_id("signed commit", &sha)?;
        verifier
            .verify(&self.repo, &sha)
            .with_context(|| format!("the commit {sha} made for the land did not verify"))?;
        let commit = signed_by::parse(&signed_by::raw(&self.repo, &sha)?)
            .map_err(|e| anyhow::anyhow!("{sha}: {e:#}"))?;
        if commit.message != message {
            bail!("{sha} carries a message other than the one cake composed; nothing was sent");
        }
        held(
            &signed_by::Parts {
                tree: commit.tree,
                parents: commit.parents,
            },
            &sha,
        )?;
        self.set_out(&sha)?;
        Ok(SealedRepo {
            scratch: self,
            commit: sha,
        })
    }
}

/// A scratch repository whose one ref, [`OUT_REF`], is `commit`, and nothing else: the only
/// thing [`crate::trunk::push_args`] sends from. Only [`Scratch::adopt`] and [`Scratch::sign`]
/// make one.
#[derive(Debug)]
pub struct SealedRepo {
    scratch: Scratch,
    commit: String,
}

impl SealedRepo {
    /// The commit's full id.
    pub fn commit(&self) -> &str {
        &self.commit
    }

    /// The repository's path.
    pub fn repo(&self) -> &Path {
        self.scratch.repo()
    }

    /// Have the sealed commit in `to` (the state clone) as well, so it can be recorded and read
    /// there: fetched from the scratch repository by its full id, hashed again, and, when a
    /// `verifier` is given (a commit made with the user's own key), verified there again. No ref
    /// is written; the caller names it.
    pub fn bring_back(&self, to: &Path, verifier: Option<&signed_by::Verifier>) -> Result<()> {
        git_guard::check_caller_repo(to, &self.scratch.home)?;
        let mut c = pinned_tools::sealed_git(&self.scratch.home)?;
        harden(&mut c, Reach::Local)?;
        c.arg("-C")
            .arg(to)
            .args(["-c", "protocol.version=2", "-c", "uploadpack.allowAnySHA1InWant=true"])
            .args(git_guard::fetch(&["-q", "--no-tags", "--no-write-fetch-head", "--"]))
            .arg(self.scratch.repo())
            .arg(&self.commit);
        run(c, "bring the sealed commit back into the state clone by id")?;
        signed_by::raw(to, &self.commit)
            .with_context(|| format!("the commit read for {} is not {}", self.commit, self.commit))?;
        if let Some(v) = verifier {
            v.verify(to, &self.commit)
                .with_context(|| format!("the commit {} did not verify in the state clone", self.commit))?;
        }
        Ok(())
    }

    /// A pinned, sealed git for the push (credential helper, ssh and agent), set to this
    /// repository and carrying [`git_guard::args`] (https alone); the push arguments come from
    /// [`crate::trunk::push_args`].
    pub fn transport(&self) -> Result<Command> {
        self.scratch.transport()
    }

    /// After a push: ask the remote at `url` what `refs/heads/<branch>` is, and refuse unless it is
    /// this commit. The one line asked for, by its full name, and nothing but the commit passes.
    pub fn confirm(&self, url: &str, branch: &str) -> Result<()> {
        if url.starts_with('-') || url.chars().any(char::is_whitespace) {
            bail!("`{}` is not a URL to read", redact(url));
        }
        let want = format!("refs/heads/{branch}");
        let mut c = self.transport()?;
        c.args(["ls-remote", "--", url, &want]);
        let out = run(c, "ask the remote what the branch is")?;
        let mut lines = out.lines().filter(|l| !l.trim().is_empty());
        let (Some(line), None) = (lines.next(), lines.next()) else {
            bail!("the remote does not answer with exactly one line for {want}; {} is not confirmed", self.commit);
        };
        match line.split_once('\t') {
            Some((id, name)) if name == want && id == self.commit => Ok(()),
            _ => bail!(
                "the remote answers `{}` for {want}, not {}",
                redact(line),
                self.commit
            ),
        }
    }

    /// A handle with no repository behind it, for the tests of the code that takes one.
    #[cfg(test)]
    pub(crate) fn fake(commit: &str) -> SealedRepo {
        let dir = tempfile::tempdir().expect("tempdir");
        SealedRepo {
            scratch: Scratch {
                repo: dir.path().join("repo.git"),
                dir,
                home: PathBuf::from("/nonexistent"),
            },
            commit: commit.to_string(),
        }
    }
}

/// Run `c` (no stdin), its stdout back; a failure names `what` and git's stderr with userinfo
/// removed ([`redact`]).
fn run(mut c: Command, what: &str) -> Result<String> {
    let o = c
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("{what}: run git"))?;
    if !o.status.success() {
        bail!(
            "{what}: git failed ({}): {}",
            o.status,
            redact(String::from_utf8_lossy(&o.stderr).trim())
        );
    }
    String::from_utf8(o.stdout).map_err(|_| anyhow::anyhow!("{what}: git printed non-text"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `Redacted` keeps only the redacted text: Display, Debug, Serialize, `as_str`, the deref
    /// and both `From`s all show it without the userinfo; a JSON record and a writer passed a URL
    /// with its userinfo give it back without, a URL split across two writes included.
    #[test]
    fn a_redacted_value_and_every_redacting_sink_drop_a_urls_userinfo() {
        let raw = "fetch https://user:secret@h.invalid/o/r.git failed";
        let r = Redacted::new(raw);
        let shown = [
            r.to_string(),
            format!("{r:?}"),
            serde_json::to_string(&r).unwrap(),
            r.as_str().to_string(),
            (*r).to_string(),
            Redacted::from(raw.to_string()).to_string(),
            Redacted::from(raw).to_string(),
        ];
        for t in &shown {
            assert!(!t.contains("secret") && t.contains("h.invalid/o/r.git"), "{t}");
        }
        let mut m = serde_json::Map::new();
        m.insert("reason".into(), raw.into());
        m.insert("list".into(), serde_json::json!([raw, 1, null]));
        m.insert(raw.into(), serde_json::json!({"deep": raw}));
        let v = redacted_json(&serde_json::Value::Object(m));
        let t = v.to_string();
        assert!(!t.contains("secret") && t.contains("h.invalid/o/r.git"), "{t}");

        let mut w = RedactingWriter::new(Vec::new());
        std::io::Write::write_all(&mut w, b"one https://user:sec").unwrap();
        std::io::Write::write_all(&mut w, b"ret@h.invalid/x\ntwo https://a:b@h.invalid/z").unwrap();
        std::io::Write::flush(&mut w).unwrap();
        let out = String::from_utf8(w.inner.clone()).unwrap();
        assert_eq!(out, "one https://h.invalid/x\ntwo https://h.invalid/z");
    }

    #[test]
    fn a_refused_repository_name_or_object_id_is_printed_without_userinfo() {
        let e = format!("{:#}", remote_url("https://user:secret@h.invalid/o/r").unwrap_err());
        assert!(!e.contains("user:secret") && e.contains("h.invalid"), "{e}");
        let e = format!("{:#}", full_id("commit", "https://user:secret@h.invalid/x").unwrap_err());
        assert!(!e.contains("user:secret") && e.contains("h.invalid"), "{e}");
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let o = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.com")
            .output()
            .expect("run git");
        assert!(
            o.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        String::from_utf8(o.stdout).unwrap().trim().to_string()
    }

    #[test]
    fn redact_removes_userinfo_and_only_that() {
        assert_eq!(
            redact("fatal: unable to access 'https://x-access-token:s3cret@github.com/o/r.git/': 403"),
            "fatal: unable to access 'https://github.com/o/r.git/': 403"
        );
        assert_eq!(redact("https://user@host/p"), "https://host/p");
        assert_eq!(redact("https://github.com/o/r.git"), "https://github.com/o/r.git");
        assert_eq!(redact("no url, a@b"), "no url, a@b");
        assert_eq!(redact("a://u:p@h b://v@i"), "a://h b://i");
    }

    #[test]
    fn a_remote_url_is_built_from_the_repo_name_alone() {
        // (no CAKE_LAND_REMOTE in the unit tests' environment)
        if std::env::var_os("CAKE_LAND_REMOTE").is_none() {
            assert_eq!(remote_url("o/r").unwrap(), "https://github.com/o/r.git");
        }
        for bad in ["", "o", "o/", "/r", "o/r/x", "o/..", "-o/r", "o r/x", "o/r@evil"] {
            assert!(remote_url(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_scratch_repository_is_private_and_has_no_other_refs_or_remotes() {
        let home = tempfile::tempdir().unwrap();
        let s = Scratch::new(home.path()).unwrap();
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(s.dir()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        // under the account's own cache, not the caller's TMPDIR
        assert!(s.repo().starts_with(home.path().join(".cache/cake/seal")));
        for d in [".cache/cake", ".cache/cake/seal"] {
            let mode = std::fs::metadata(home.path().join(d)).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode & 0o077, 0, "{d}: {mode:o}");
        }
        assert_eq!(git(s.repo(), &["for-each-ref"]), "");
        assert_eq!(git(s.repo(), &["remote"]), "");
    }

    /// A directory on the way to the scratch directory that another account could write to, or
    /// that is a symbolic link, refuses: no scratch directory is made.
    #[test]
    fn a_scratch_directory_is_not_made_under_an_open_or_linked_directory() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path, m: u32| {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap()
        };
        // a group- or other-writable parent
        for (d, m) in [("", 0o777), (".cache", 0o775), (".cache/cake", 0o750), (".cache/cake/seal", 0o701)] {
            let home = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(home.path().join(".cache/cake/seal")).unwrap();
            for p in [".cache", ".cache/cake", ".cache/cake/seal"] {
                mode(&home.path().join(p), 0o700);
            }
            mode(&home.path().join(d), m);
            let e = format!("{:#}", Scratch::new(home.path()).unwrap_err());
            assert!(e.contains("is open to other accounts"), "{d} {m:o}: {e}");
            mode(&home.path().join(d), 0o700);
            assert_eq!(
                std::fs::read_dir(home.path().join(".cache/cake/seal")).unwrap().count(),
                0,
                "{d}: a scratch directory was made"
            );
        }
        // a symbolic link on the way, to a private directory of the same account
        for d in [".cache", ".cache/cake", ".cache/cake/seal"] {
            let home = tempfile::tempdir().unwrap();
            let elsewhere = tempfile::tempdir().unwrap();
            let link = home.path().join(d);
            std::fs::create_dir_all(link.parent().unwrap()).unwrap();
            for p in [".cache", ".cache/cake"] {
                let p = home.path().join(p);
                if p != link && p.is_dir() {
                    mode(&p, 0o700);
                }
            }
            std::os::unix::fs::symlink(elsewhere.path(), &link).unwrap();
            let e = format!("{:#}", Scratch::new(home.path()).unwrap_err());
            assert!(e.contains("is a symbolic link"), "{d}: {e}");
            assert_eq!(std::fs::read_dir(elsewhere.path()).unwrap().count(), 0, "{d}");
        }
    }

    #[test]
    fn the_scratch_repository_cannot_be_fed_a_different_object_under_a_commits_name() {
        let home = tempfile::tempdir().unwrap();
        let src = tempfile::tempdir().unwrap();
        git(src.path(), &["init", "-q", "--bare"]);
        let tree = git(src.path(), &["hash-object", "-t", "tree", "-w", "--stdin"]);
        let a = git(src.path(), &["commit-tree", "-m", "a", &tree]);
        let b = git(src.path(), &["commit-tree", "-m", "b", &tree]);
        assert_ne!(a, b);
        // an honest adoption works and reads back
        let sealed = Scratch::new(home.path())
            .unwrap()
            .adopt(src.path(), &a)
            .unwrap();
        assert_eq!(sealed.commit(), a);
        // the bytes of `b` placed under the name of `a` (a swapped loose file) are refused
        let s = Scratch::new(home.path()).unwrap();
        s.bring(src.path(), &[&a, &b]).unwrap();
        let loose = |id: &str| s.repo().join("objects").join(&id[..2]).join(&id[2..]);
        if loose(&a).exists() && loose(&b).exists() {
            let bytes = std::fs::read(loose(&b)).unwrap();
            let mut perm = std::fs::metadata(loose(&a)).unwrap().permissions();
            std::os::unix::fs::PermissionsExt::set_mode(&mut perm, 0o644);
            std::fs::set_permissions(loose(&a), perm).unwrap();
            std::fs::write(loose(&a), bytes).unwrap();
            assert!(signed_by::raw(s.repo(), &a).is_err());
        }
        // a name is not an id: nothing but a full id is asked for
        for name in ["main", "HEAD", "refs/heads/main", "abc123", &a.to_uppercase()] {
            assert!(Scratch::new(home.path()).unwrap().adopt(src.path(), name).is_err());
        }
    }
}
