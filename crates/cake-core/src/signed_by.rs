//! Did ONE pinned SSH key sign this commit? cake's own answer, made from the commit object in a
//! local repository, never from GitHub's `verified` (which says only that some key GitHub knows
//! for some account signed it, and is GitHub's word) nor from git's `%G?` (which trusts whatever
//! allowed-signers file the ambient configuration names).
//!
//! The check, for a full commit id in a repository:
//! 1. the raw object, read in-process with gix from the repository's object database (opened
//!    isolated: no system, global or user config, no environment; read with no replacement
//!    objects and no grafts), hashed again with gix and refused unless it hashes to that id: the
//!    bytes checked are the commit named, whatever any ref, config, alternate or environment
//!    says. No git program runs;
//! 2. split as git splits it: the ONE `gpgsig` header is the signature, everything else is the
//!    payload. No signature, two, a `gpgsig-sha256` header or one that is not an SSH signature
//!    (a GPG one, GitHub's web-flow one) is refused;
//! 3. `ssh-keygen -Y verify -n git` over the payload, run by its one exact path [`SSH_KEYGEN`]
//!    (no list, no fallback, never `PATH`). Nothing is written to any file: the allowed-signers
//!    line (the pinned key alone, under its principal) and the signature reach ssh-keygen through
//!    pipes it inherits (`-f /dev/fd/N`, `-s /dev/fd/M`) and the payload on its stdin, so there is
//!    no scratch directory to choose (`TMPDIR` plays no part) or to swap a file in. Its answer must
//!    be exactly `Good "git" signature for <principal> with ED25519 key <fingerprint>`, with the
//!    pinned fingerprint; anything else is refused.
//!
//! ssh-keygen runs with the environment cleared and only `HOME` (the account's, from the password
//! database, given by the caller) and `LANG`/`LC_ALL=C` set, in `/`. The pinned key's fingerprint
//! is computed here, in-process, from the key itself, and must be the pinned one.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};

/// The one ssh-keygen the check runs: OpenSSH's own, on the sealed system volume on macOS and
/// from the openssh-client package on Linux. There is no list and no fallback: if it is not
/// there, no commit verifies.
pub const SSH_KEYGEN: &str = "/usr/bin/ssh-keygen";

/// The key type ssh-keygen names for the one kind of key pinned (`ssh-ed25519`).
const KIND: &str = "ED25519";

/// The most a pipe to ssh-keygen is given, all written before it starts: far below any pipe's
/// capacity, so the write never waits on a reader. An ed25519 signature's armor is ~300 bytes.
const PIPE_MAX: usize = 4096;

/// One pinned signing key: who it is (`principal`), the public key line (`ssh-ed25519 AAAA…`,
/// two words, no comment) and its SHA256 fingerprint (`SHA256:…`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Key {
    pub principal: String,
    pub public: String,
    pub fingerprint: String,
}

/// A commit that verified: the principal and the fingerprint of the key that signed it, and the
/// tree and parents its verified bytes name (for a caller to hold against what it asked for).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signed {
    pub principal: String,
    pub fingerprint: String,
    pub tree: String,
    pub parents: Vec<String>,
}

/// The tree and parents of a commit, read from its rehashed bytes ([`raw`]), never from git's
/// view of it (which grafts and replace refs can change).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parts {
    pub tree: String,
    pub parents: Vec<String>,
}

/// The check, with its pinned key. It holds no file and no directory.
#[derive(Debug)]
pub struct Verifier {
    /// the account's home directory (from the password database, never `$HOME`): the only
    /// `HOME` ssh-keygen sees
    home: PathBuf,
    key: Key,
    /// `<principal> ssh-ed25519 <base64>`: the allowed-signers file ssh-keygen reads, whole
    allowed: String,
}

/// A principal ssh-keygen reads as itself: no space, no pattern character, no list.
fn plain_principal(p: &str) -> bool {
    !p.is_empty()
        && p.bytes()
            .all(|b| b.is_ascii_graphic() && !matches!(b, b',' | b'*' | b'?' | b'!' | b'"' | b'#'))
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard base64 with its padding, canonical (no stray bits), or nothing.
fn b64_decode(s: &str) -> Option<Vec<u8>> {
    let s = s.as_bytes();
    if s.is_empty() || s.len() % 4 != 0 {
        return None;
    }
    let pad = s.iter().rev().take_while(|&&b| b == b'=').count();
    if pad > 2 {
        return None;
    }
    let mut out = Vec::with_capacity(s.len() / 4 * 3);
    let (mut acc, mut bits) = (0u32, 0u32);
    for &c in &s[..s.len() - pad] {
        let v = B64.iter().position(|&x| x == c)? as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    (acc == 0).then_some(out)
}

/// Base64 without padding, as OpenSSH writes a SHA256 fingerprint.
fn b64_unpadded(d: &[u8]) -> String {
    let mut out = String::with_capacity(d.len().div_ceil(3) * 4);
    for ch in d.chunks(3) {
        let b = [ch[0], *ch.get(1).unwrap_or(&0), *ch.get(2).unwrap_or(&0)];
        let v = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..=ch.len() {
            out.push(B64[((v >> (18 - 6 * i)) & 63) as usize] as char);
        }
    }
    out
}

/// The SHA256 fingerprint of an `ssh-ed25519` public key (its base64 blob), as OpenSSH computes
/// it: the hash of the decoded blob, base64 without padding. The blob must be exactly an ed25519
/// key: the string `ssh-ed25519` and 32 bytes, each length-prefixed, and nothing more.
pub fn fingerprint(blob_b64: &str) -> Result<String> {
    let blob = b64_decode(blob_b64).context("the pinned key is not base64")?;
    let mut want = Vec::with_capacity(51);
    want.extend_from_slice(&11u32.to_be_bytes());
    want.extend_from_slice(b"ssh-ed25519");
    want.extend_from_slice(&32u32.to_be_bytes());
    if blob.len() != want.len() + 32 || !blob.starts_with(&want) {
        bail!("the pinned key is not one ssh-ed25519 key");
    }
    Ok(format!("SHA256:{}", b64_unpadded(&Sha256::digest(&blob))))
}

/// Is ssh-keygen's stdout exactly the good answer for `principal` and `fingerprint`? One line,
/// nothing else, the pinned fingerprint word for word.
fn good(stdout: &[u8], principal: &str, fingerprint: &str) -> bool {
    let want = format!("Good \"git\" signature for {principal} with {KIND} key {fingerprint}\n");
    stdout == want.as_bytes()
}

/// A pipe holding `content` and closed for writing: the read end, for a child to inherit.
fn pipe_of(content: &[u8]) -> Result<std::io::PipeReader> {
    if content.len() > PIPE_MAX {
        bail!("{} bytes is more than the check passes to ssh-keygen", content.len());
    }
    let (r, mut w) = std::io::pipe().context("make a pipe")?;
    w.write_all(content).context("write a pipe")?;
    drop(w);
    Ok(r)
}

impl Verifier {
    /// The check of `key`, refused unless `key` is one plain principal and one ssh-ed25519 key
    /// whose fingerprint, computed here, is the pinned one, and [`SSH_KEYGEN`] is there. `home`
    /// is the account's home directory, from the password database.
    pub fn new(home: PathBuf, key: Key) -> Result<Verifier> {
        if !home.is_absolute() {
            bail!("the home directory {} is not an absolute path", home.display());
        }
        if !Path::new(SSH_KEYGEN).is_file() {
            bail!("no {SSH_KEYGEN} (the signature check runs it by that one path, never from PATH)");
        }
        if !plain_principal(&key.principal) {
            bail!("the pinned principal `{}` is not one plain name", key.principal);
        }
        let words: Vec<&str> = key.public.split_whitespace().collect();
        if words.len() != 2 || words[0] != "ssh-ed25519" || key.public.contains('\n') {
            bail!("the pinned key is not one `ssh-ed25519 <base64>` line");
        }
        let computed = fingerprint(words[1])?;
        if computed != key.fingerprint {
            bail!(
                "the pinned key's fingerprint is {computed}, not the pinned fingerprint {}; nothing is trusted",
                key.fingerprint
            );
        }
        let allowed = format!("{} {} {}\n", key.principal, words[0], words[1]);
        Ok(Verifier { home, key, allowed })
    }

    pub fn key(&self) -> &Key {
        &self.key
    }

    /// [`SSH_KEYGEN`], with nothing of the caller's environment, in `/`.
    fn sealed(&self) -> Command {
        let mut c = Command::new(SSH_KEYGEN);
        c.env_clear()
            .env("HOME", &self.home)
            .env("LANG", "C")
            .env("LC_ALL", "C")
            .current_dir("/")
            .stdin(Stdio::null());
        c
    }

    /// Did the pinned key sign commit `sha` of `repo`? `Ok` only when it did, with the tree and
    /// parents its verified bytes name; the error says why not.
    pub fn verify(&self, repo: &Path, sha: &str) -> Result<Signed> {
        use std::os::fd::AsRawFd;
        use std::os::unix::process::CommandExt;
        let raw = raw(repo, sha)?;
        let parts = parts_of(&raw).map_err(|e| anyhow::anyhow!("{sha}: {e:#}"))?;
        let (payload, signature) = split(&raw).map_err(|e| anyhow::anyhow!("{sha}: {e:#}"))?;
        let allowed = pipe_of(self.allowed.as_bytes())?;
        let sig = pipe_of(signature.as_bytes())?;
        let (a, s) = (allowed.as_raw_fd(), sig.as_raw_fd());
        let mut c = self.sealed();
        c.args(["-Y", "verify", "-n", "git", "-f"])
            .arg(format!("/dev/fd/{a}"))
            .arg("-I")
            .arg(&self.key.principal)
            .arg("-s")
            .arg(format!("/dev/fd/{s}"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // SAFETY: between fork and exec only fcntl runs, which is async-signal-safe. The two read
        // ends are close-on-exec in this process (std makes every pipe so); in the child alone
        // that flag is cleared on exactly these two, so ssh-keygen inherits them and nothing else.
        unsafe {
            c.pre_exec(move || {
                for fd in [a, s] {
                    if libc::fcntl(fd, libc::F_SETFD, 0) == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
        let mut child = c.spawn().context("run ssh-keygen -Y verify")?;
        drop((allowed, sig));
        let mut stdin = child.stdin.take().context("no stdin")?;
        // a child that stops reading early must not leave this write blocked
        let writer = std::thread::spawn(move || stdin.write_all(&payload));
        let o = child.wait_with_output().context("run ssh-keygen -Y verify")?;
        let _ = writer.join();
        if !o.status.success() || !good(&o.stdout, &self.key.principal, &self.key.fingerprint) {
            bail!(
                "{sha} is not signed by {} ({}): ssh-keygen said `{}` `{}`",
                self.key.principal,
                self.key.fingerprint,
                String::from_utf8_lossy(&o.stdout).trim(),
                String::from_utf8_lossy(&o.stderr).trim()
            );
        }
        Ok(Signed {
            principal: self.key.principal.clone(),
            fingerprint: self.key.fingerprint.clone(),
            tree: parts.tree,
            parents: parts.parents,
        })
    }
}

/// The raw commit object `sha` in `repo`, read in-process, refused unless its bytes hash to `sha`.
///
/// The repository is opened isolated (no system, global or user config, no environment), and the
/// object is read from its object database directly, which knows no replacement objects and no
/// grafts. The bytes are hashed again in any case, so whatever is read (from a pack, a loose
/// file or an alternate) stands for `sha` only if it is `sha`.
pub fn raw(repo: &Path, sha: &str) -> Result<Vec<u8>> {
    if sha.len() != 40 || !sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        bail!("`{sha}` is not a full commit id");
    }
    let id = gix::ObjectId::from_hex(sha.as_bytes()).map_err(|e| e.into_error())?;
    let git = gix::open_opts(
        repo,
        gix::open::Options::default().permissions(gix::open::Permissions::isolated()),
    )
    .with_context(|| format!("open {}", repo.display()))?;
    let hash = git.object_hash();
    let objects = gix::odb::at(git.common_dir().join("objects"), hash)
        .with_context(|| format!("open the objects of {}", repo.display()))?;
    let mut buf = Vec::new();
    let data = gix::objs::Find::try_find(&objects, &id, &mut buf)
        .map_err(|e| e.into_error())?
        .ok_or_else(|| anyhow::anyhow!("{sha} is not an object in {}", repo.display()))?;
    if data.kind != gix::objs::Kind::Commit {
        bail!("{sha} is a {}, not a commit", data.kind);
    }
    let bytes = data.data.to_vec();
    let hashed = commit_id(&bytes)?;
    if hashed != sha {
        bail!("the object read for {sha} hashes to `{hashed}`, not to {sha}");
    }
    Ok(bytes)
}

/// The id of a commit object of these bytes (sha1, as the repositories cake reads are).
pub fn commit_id(bytes: &[u8]) -> Result<String> {
    Ok(
        gix::objs::compute_hash(gix::hash::Kind::Sha1, gix::objs::Kind::Commit, bytes)
            .map_err(|e| e.into_error())?
            .to_string(),
    )
}

/// The tree and parents of commit `sha` in `repo`, from its rehashed bytes ([`raw`]).
pub fn parts(repo: &Path, sha: &str) -> Result<Parts> {
    parts_of(&raw(repo, sha)?).map_err(|e| anyhow::anyhow!("{sha}: {e:#}"))
}

/// A commit's `tree` line (the first) and the `parent` lines straight after it, each a full id.
fn parts_of(raw: &[u8]) -> Result<Parts> {
    let id = |v: &[u8]| -> Option<String> {
        (v.len() == 40 && v.iter().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
            .then(|| String::from_utf8_lossy(v).into_owned())
    };
    let mut lines = raw.split(|&b| b == b'\n');
    let tree = lines
        .next()
        .and_then(|l| l.strip_prefix(b"tree "))
        .and_then(id)
        .context("its first line is not `tree <id>`")?;
    let mut parents = vec![];
    for l in lines {
        match l.strip_prefix(b"parent ") {
            Some(p) => parents.push(id(p).context("a parent line is not `parent <id>`")?),
            None => break,
        }
    }
    Ok(Parts { tree, parents })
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

    #[test]
    fn the_fingerprint_is_openssh_s_and_only_an_ed25519_key_has_one() {
        // Bobby's git signing key, as approvers.rs pins it: `ssh-keygen -l -E sha256` says this
        assert_eq!(
            fingerprint("AAAAC3NzaC1lZDI1NTE5AAAAIPTkNpBbmLH/sBG4oNFWP0VTCLxtLaPRxh+OrXTIQVbk")
                .unwrap(),
            "SHA256:UjassJ0X7kOsmZ5KH0+0GjjbSmJ4iB5Alv+NvimyxPU"
        );
        for bad in [
            "AAAAC3NzaC1lZDI1NTE5AAAAIPTkNpBbmLH/sBG4oNFWP0VTCLxtLaPRxh+OrXTIQVb",
            "AAAAC3NzaC1lZDI1NTE5AAAAIPTkNpBbmLH/sBG4oNFWP0VTCLxtLaPRxh+OrXTIQVbkAA==",
            "AAAAB3NzaC1yc2EAAAADAQABAAABAQ==",
            "",
        ] {
            assert!(fingerprint(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn only_the_exact_good_line_for_the_pinned_fingerprint_is_good() {
        let (p, fp) = ("b@example.com", "SHA256:UjassJ0X7kOsmZ5KH0+0GjjbSmJ4iB5Alv+NvimyxPU");
        let line = |p: &str, fp: &str| format!("Good \"git\" signature for {p} with ED25519 key {fp}\n");
        assert!(good(line(p, fp).as_bytes(), p, fp));
        // ssh-keygen answering Good for any other key, principal or with anything more is not good
        let other = "SHA256:i0DbDAYzAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
        assert!(!good(line(p, other).as_bytes(), p, fp));
        assert!(!good(line("x@example.com", fp).as_bytes(), p, fp));
        assert!(!good(format!("{}{}", line(p, fp), line(p, other)).as_bytes(), p, fp));
        assert!(!good(line(p, fp).trim_end().as_bytes(), p, fp));
        assert!(!good(b"", p, fp));
    }

    #[test]
    fn the_tree_and_parents_are_the_lines_the_object_starts_with() {
        let t = "a".repeat(40);
        let (p1, p2) = ("b".repeat(40), "c".repeat(40));
        let raw = format!("tree {t}\nparent {p1}\nparent {p2}\nauthor a\n\nparent {t}\n");
        let parts = parts_of(raw.as_bytes()).unwrap();
        assert_eq!(parts, Parts { tree: t.clone(), parents: vec![p1, p2] });
        assert!(parts_of(format!("parent {t}\ntree {t}\n").as_bytes()).is_err());
        assert!(parts_of(b"tree abc\n").is_err());
        assert!(parts_of(format!("tree {t}\nparent xyz\n").as_bytes()).is_err());
    }

    #[test]
    fn base64_is_canonical() {
        assert_eq!(b64_decode("YWJj").unwrap(), b"abc");
        assert_eq!(b64_decode("YWI=").unwrap(), b"ab");
        assert!(b64_decode("YWJ=").is_none(), "stray bits");
        assert!(b64_decode("YW=I").is_none());
        assert_eq!(b64_unpadded(b"ab"), "YWI");
        assert_eq!(b64_unpadded(b"abc"), "YWJj");
    }
}
