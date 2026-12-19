//! Did ONE pinned SSH key sign this commit? cake's own answer, made from the commit object in a
//! local repository, never from GitHub's `verified` (which says only that some key GitHub knows
//! for some account signed it, and is GitHub's word).
//!
//! The check, for a full commit id in a repository:
//! 1. the raw object (`git --no-replace-objects cat-file commit <id>`), hashed again
//!    (`git hash-object -t commit --stdin`) and refused unless it hashes to that id: the bytes
//!    checked are the commit named, not a replacement or another object;
//! 2. split as git splits it: the ONE `gpgsig` header is the signature, everything else is the
//!    payload. No signature, two, a `gpgsig-sha256` header or one that is not an SSH signature
//!    (a GPG one, GitHub's web-flow one) is refused;
//! 3. `ssh-keygen -Y verify -n git` over the payload, against an allowed-signers file this
//!    verifier wrote itself, holding the pinned key alone under its principal. Its answer must be
//!    exactly `Good "git" signature for <principal> with <TYPE> key <fingerprint>`, with the
//!    pinned fingerprint; anything else is refused.
//!
//! No ambient setting chooses anything: git and ssh-keygen are run by the absolute paths given
//! ([`Tools`], resolved once from a fixed list of places, never `PATH`), with the environment
//! cleared and only `HOME` (the account's, from the password database), `LANG`/`LC_ALL=C`,
//! `GIT_CONFIG_NOSYSTEM=1`, `GIT_CONFIG_GLOBAL=/dev/null`, `GIT_NO_REPLACE_OBJECTS=1` and
//! `GIT_TERMINAL_PROMPT=0` set. git is never asked to verify (so no `gpg.*` setting is read), and
//! the key's fingerprint is checked against the pinned one when the verifier is made.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

/// One pinned signing key: who it is (`principal`), the public key line (`ssh-ed25519 AAAA…`,
/// two words, no comment) and its SHA256 fingerprint (`SHA256:…`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Key {
    pub principal: String,
    pub public: String,
    pub fingerprint: String,
}

/// The two programs the check runs, by absolute path, and the account's home directory (from the
/// password database, never `$HOME`), which is the only `HOME` they see.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tools {
    pub git: PathBuf,
    pub ssh_keygen: PathBuf,
    pub home: PathBuf,
}

/// Where [`Tools::resolve`] looks for git, in order (`~` is the account's home, `@` its name).
/// `PATH` is never read. On macOS `/usr/bin/git` is not a git but Xcode's shim, which picks a git
/// by `DEVELOPER_DIR` and xcode-select: it is not on the list there.
#[cfg(target_os = "macos")]
pub const GIT_AT: &[&str] = &[
    "~/.nix-profile/bin/git",
    "/etc/profiles/per-user/@/bin/git",
    "/run/current-system/sw/bin/git",
    "/nix/var/nix/profiles/default/bin/git",
];
#[cfg(not(target_os = "macos"))]
pub const GIT_AT: &[&str] = &[
    "/usr/bin/git",
    "/run/current-system/sw/bin/git",
    "/etc/profiles/per-user/@/bin/git",
    "/nix/var/nix/profiles/default/bin/git",
    "~/.nix-profile/bin/git",
];
/// Where [`Tools::resolve`] looks for ssh-keygen, in order. `/usr/bin/ssh-keygen` is OpenSSH's
/// own on macOS (on the sealed system volume) as on Linux.
pub const SSH_KEYGEN_AT: &[&str] = &[
    "/usr/bin/ssh-keygen",
    "/run/current-system/sw/bin/ssh-keygen",
    "/etc/profiles/per-user/@/bin/ssh-keygen",
    "/nix/var/nix/profiles/default/bin/ssh-keygen",
    "~/.nix-profile/bin/ssh-keygen",
];

/// The first of `places` that is a file, with `~` and `@` filled in, its links resolved.
fn first_at(places: &[&str], home: &Path, user: &str) -> Option<PathBuf> {
    places
        .iter()
        .map(|p| match p.strip_prefix("~/") {
            Some(rest) => home.join(rest),
            None => PathBuf::from(p.replace('@', user)),
        })
        .find(|p| p.is_file())
        .and_then(|p| p.canonicalize().ok())
}

impl Tools {
    /// git and ssh-keygen from the first of [`GIT_AT`] and [`SSH_KEYGEN_AT`] that has each, for
    /// the account `user` whose home is `home` (both from the password database). `PATH` plays
    /// no part. Resolved once, by the caller, before any check.
    pub fn resolve(home: &Path, user: &str) -> Result<Tools> {
        if user.is_empty() || user.contains('/') {
            bail!("`{user}` is not an account name");
        }
        let find = |name: &str, places: &[&str]| {
            first_at(places, home, user).ok_or_else(|| {
                anyhow::anyhow!(
                    "no {name} at {} (the signature check runs it by a fixed path, never from PATH)",
                    places.join(", ")
                )
            })
        };
        Tools::at(
            find("git", GIT_AT)?,
            find("ssh-keygen", SSH_KEYGEN_AT)?,
            home.to_path_buf(),
        )
    }

    /// Both programs given by absolute path, and both files; `home` absolute.
    pub fn at(git: PathBuf, ssh_keygen: PathBuf, home: PathBuf) -> Result<Tools> {
        for p in [&git, &ssh_keygen] {
            if !p.is_absolute() || !p.is_file() {
                bail!("{} is not an absolute path to a program", p.display());
            }
        }
        if !home.is_absolute() {
            bail!("the home directory {} is not an absolute path", home.display());
        }
        Ok(Tools {
            git,
            ssh_keygen,
            home,
        })
    }
}

/// A commit that verified: the principal and the fingerprint of the key that signed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signed {
    pub principal: String,
    pub fingerprint: String,
}

/// The check, with its pinned key and its own directory (the allowed-signers file, the signature).
#[derive(Debug)]
pub struct Verifier {
    tools: Tools,
    key: Key,
    /// the key type ssh-keygen names (`ED25519`)
    kind: String,
    dir: tempfile::TempDir,
    allowed: PathBuf,
}

/// A principal ssh-keygen reads as itself: no space, no pattern character, no list.
fn plain_principal(p: &str) -> bool {
    !p.is_empty()
        && p.bytes()
            .all(|b| b.is_ascii_graphic() && !matches!(b, b',' | b'*' | b'?' | b'!' | b'"' | b'#'))
}

impl Verifier {
    /// Write the allowed-signers file of `key` alone, and refuse unless ssh-keygen gives the key
    /// the pinned fingerprint.
    pub fn new(tools: Tools, key: Key) -> Result<Verifier> {
        if !plain_principal(&key.principal) {
            bail!("the pinned principal `{}` is not one plain name", key.principal);
        }
        let words: Vec<&str> = key.public.split_whitespace().collect();
        if words.len() != 2 || !words[0].starts_with("ssh-") || key.public.contains('\n') {
            bail!("the pinned key is not one `ssh-<type> <base64>` line");
        }
        if !key.fingerprint.starts_with("SHA256:") {
            bail!("the pinned fingerprint is not a SHA256 one");
        }
        let dir = tempfile::Builder::new()
            .prefix("cake-signed-by.")
            .tempdir()
            .context("make the signature check's directory")?;
        let public = dir.path().join("key.pub");
        std::fs::write(&public, format!("{} {}\n", words[0], words[1]))?;
        let allowed = dir.path().join("allowed_signers");
        std::fs::write(
            &allowed,
            format!("{} {} {}\n", key.principal, words[0], words[1]),
        )?;
        let mut v = Verifier {
            tools,
            key,
            kind: String::new(),
            dir,
            allowed,
        };
        // `256 SHA256:… no comment (ED25519)`
        let o = v
            .sealed(&v.tools.ssh_keygen)
            .args(["-l", "-E", "sha256", "-f"])
            .arg(&public)
            .output()
            .context("run ssh-keygen -l")?;
        let line = String::from_utf8_lossy(&o.stdout).trim().to_string();
        let f: Vec<&str> = line.split_whitespace().collect();
        if !o.status.success() || f.len() < 3 || f[1] != v.key.fingerprint {
            bail!(
                "the pinned key's fingerprint is not the pinned fingerprint {} (ssh-keygen: {line}); nothing is trusted",
                v.key.fingerprint
            );
        }
        let last = f[f.len() - 1];
        let kind = last
            .strip_prefix('(')
            .and_then(|k| k.strip_suffix(')'))
            .filter(|k| !k.is_empty() && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
            .ok_or_else(|| anyhow::anyhow!("ssh-keygen named no key type: {line}"))?;
        v.kind = kind.to_string();
        Ok(v)
    }

    pub fn key(&self) -> &Key {
        &self.key
    }

    /// A program by its absolute path, with nothing of the caller's environment.
    fn sealed(&self, program: &Path) -> Command {
        let mut c = Command::new(program);
        c.env_clear()
            .env("HOME", &self.tools.home)
            .env("LANG", "C")
            .env("LC_ALL", "C")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .current_dir(self.dir.path())
            .stdin(Stdio::null());
        c
    }

    fn piped(&self, mut c: Command, input: &[u8]) -> Result<std::process::Output> {
        let mut child = c
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let mut stdin = child.stdin.take().context("no stdin")?;
        // a child that stops reading early must not leave this write blocked
        let input = input.to_vec();
        let writer = std::thread::spawn(move || stdin.write_all(&input));
        let o = child.wait_with_output()?;
        let _ = writer.join();
        Ok(o)
    }

    /// The raw commit object `sha` in `repo`, refused unless its bytes hash to `sha`.
    fn raw(&self, repo: &Path, sha: &str) -> Result<Vec<u8>> {
        if sha.len() != 40 || !sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            bail!("`{sha}` is not a full commit id");
        }
        let o = self
            .sealed(&self.tools.git)
            .arg("--no-replace-objects")
            .arg("-C")
            .arg(repo)
            .args(["cat-file", "commit", sha])
            .output()
            .context("run git cat-file")?;
        if !o.status.success() {
            bail!(
                "{sha} is not a commit in {} ({})",
                repo.display(),
                String::from_utf8_lossy(&o.stderr).trim()
            );
        }
        let mut c = self.sealed(&self.tools.git);
        c.arg("-C")
            .arg(repo)
            .args(["hash-object", "-t", "commit", "--stdin"]);
        let h = self.piped(c, &o.stdout).context("run git hash-object")?;
        let id = String::from_utf8_lossy(&h.stdout).trim().to_string();
        if !h.status.success() || id != sha {
            bail!("the object read for {sha} hashes to `{id}`, not to {sha}");
        }
        Ok(o.stdout)
    }

    /// Did the pinned key sign commit `sha` of `repo`? `Ok` only when it did; the error says why
    /// not.
    pub fn verify(&self, repo: &Path, sha: &str) -> Result<Signed> {
        // the programs run in this verifier's own directory: a relative path would mean another
        let repo = repo
            .canonicalize()
            .with_context(|| format!("resolve {}", repo.display()))?;
        let raw = self.raw(&repo, sha)?;
        let (payload, signature) = split(&raw).map_err(|e| anyhow::anyhow!("{sha}: {e:#}"))?;
        let sig = self.dir.path().join(format!("{sha}.sig"));
        std::fs::write(&sig, &signature)?;
        let mut c = self.sealed(&self.tools.ssh_keygen);
        c.args(["-Y", "verify", "-n", "git", "-f"])
            .arg(&self.allowed)
            .arg("-I")
            .arg(&self.key.principal)
            .arg("-s")
            .arg(&sig);
        let o = self.piped(c, &payload).context("run ssh-keygen -Y verify");
        let _ = std::fs::remove_file(&sig);
        let o = o?;
        let said = String::from_utf8_lossy(&o.stdout);
        let want = format!(
            "Good \"git\" signature for {} with {} key {}",
            self.key.principal, self.kind, self.key.fingerprint
        );
        if !o.status.success() || said.strip_suffix('\n').unwrap_or(&said) != want {
            bail!(
                "{sha} is not signed by {} ({}): ssh-keygen said `{}` `{}`",
                self.key.principal,
                self.key.fingerprint,
                said.trim(),
                String::from_utf8_lossy(&o.stderr).trim()
            );
        }
        Ok(Signed {
            principal: self.key.principal.clone(),
            fingerprint: self.key.fingerprint.clone(),
        })
    }
}

/// A raw commit object, split as git splits a signed one: (the payload, the signature). The
/// payload is the object without its one `gpgsig` header (that line and its continuation lines);
/// the signature is that header's value, each continuation line without its leading space.
/// Refused: no `gpgsig` header, more than one, a `gpgsig-sha256` header, or a signature that is
/// not an SSH one.
pub fn split(raw: &[u8]) -> Result<(Vec<u8>, String)> {
    let end = raw
        .windows(2)
        .position(|w| w == b"\n\n")
        .map(|i| i + 1)
        .unwrap_or(raw.len());
    let mut payload = Vec::with_capacity(raw.len());
    let mut sig: Vec<u8> = vec![];
    let mut headers = 0usize;
    let mut in_sig = false;
    let mut at = 0;
    while at < end {
        let stop = raw[at..end]
            .iter()
            .position(|&b| b == b'\n')
            .map(|i| at + i + 1)
            .unwrap_or(end);
        let line = &raw[at..stop];
        if let Some(rest) = line.strip_prefix(b"gpgsig ") {
            headers += 1;
            in_sig = true;
            sig.extend_from_slice(rest);
        } else if in_sig && line.first() == Some(&b' ') {
            sig.extend_from_slice(&line[1..]);
        } else {
            in_sig = false;
            if line.starts_with(b"gpgsig-sha256 ") {
                bail!("it carries a gpgsig-sha256 header, which this check does not read");
            }
            payload.extend_from_slice(line);
        }
        at = stop;
    }
    payload.extend_from_slice(&raw[end..]);
    match headers {
        0 => bail!("it carries no signature"),
        1 => {}
        n => bail!("it carries {n} signature headers"),
    }
    if raw[..end].contains(&b'\r') {
        bail!("its header carries a carriage return");
    }
    let sig = String::from_utf8(sig).map_err(|_| anyhow::anyhow!("its signature is not text"))?;
    armor(&sig)?;
    Ok((payload, sig))
}

const BEGIN: &str = "-----BEGIN SSH SIGNATURE-----";
const END: &str = "-----END SSH SIGNATURE-----";

/// An SSH signature's armor, exactly: the BEGIN line, at least one line of base64, the END line,
/// each ending in a newline, and nothing before, between or after.
fn armor(sig: &str) -> Result<()> {
    if sig.starts_with("-----BEGIN PGP") || !sig.starts_with(BEGIN) {
        bail!(
            "its signature is not an SSH signature (a GPG or GitHub web-flow one is not the pinned key's)"
        );
    }
    let Some(body) = sig.strip_suffix('\n') else {
        bail!("its signature does not end with a newline");
    };
    let lines: Vec<&str> = body.split('\n').collect();
    if lines.len() < 3 || lines[0] != BEGIN || lines[lines.len() - 1] != END {
        bail!("its signature's armor is not one BEGIN line, base64 lines and one END line");
    }
    let middle = &lines[1..lines.len() - 1];
    let base64 = |l: &str| {
        !l.is_empty()
            && l.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
    };
    if !middle.iter().all(|l| base64(l)) {
        bail!("its signature's armor holds a line that is not base64");
    }
    // `=` only as padding, at the very end
    let joined: String = middle.concat();
    let unpadded = joined.trim_end_matches('=');
    if unpadded.contains('=') || joined.len() - unpadded.len() > 2 || joined.len() % 4 != 0 {
        bail!("its signature's armor is not whole base64 (truncated?)");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIGNED: &[u8] = b"tree t\nparent p\nauthor a\ncommitter c\ngpgsig -----BEGIN SSH SIGNATURE-----\n AAAA\n -----END SSH SIGNATURE-----\n\nmessage\n\ngpgsig in the message\n";

    #[test]
    fn the_signature_is_the_one_gpgsig_header_and_the_payload_is_the_rest() {
        let (payload, sig) = split(SIGNED).unwrap();
        assert_eq!(
            payload,
            b"tree t\nparent p\nauthor a\ncommitter c\n\nmessage\n\ngpgsig in the message\n"
        );
        assert_eq!(
            sig,
            "-----BEGIN SSH SIGNATURE-----\nAAAA\n-----END SSH SIGNATURE-----\n"
        );
    }

    #[test]
    fn no_signature_two_a_sha256_one_or_a_gpg_one_is_refused() {
        assert!(split(b"tree t\nparent p\n\ngpgsig -----BEGIN SSH SIGNATURE-----\n").is_err());
        let two = b"tree t\ngpgsig -----BEGIN SSH SIGNATURE-----\n -----END SSH SIGNATURE-----\ngpgsig -----BEGIN SSH SIGNATURE-----\n -----END SSH SIGNATURE-----\n\nm\n";
        assert!(split(two).is_err());
        let sha256 = b"tree t\ngpgsig -----BEGIN SSH SIGNATURE-----\n -----END SSH SIGNATURE-----\ngpgsig-sha256 x\n\nm\n";
        assert!(split(sha256).is_err());
        let gpg = b"tree t\ngpgsig -----BEGIN PGP SIGNATURE-----\n \n wsBc\n -----END PGP SIGNATURE-----\n\nm\n";
        let e = split(gpg).unwrap_err().to_string();
        assert!(e.contains("not an SSH signature"), "{e}");
    }

    #[test]
    fn a_principal_is_one_plain_name() {
        assert!(plain_principal("1240090+bdelanghe@users.noreply.github.com"));
        for bad in ["", "a b", "a,b", "*", "a?", "!a", "\"a\""] {
            assert!(!plain_principal(bad), "{bad}");
        }
    }
}
