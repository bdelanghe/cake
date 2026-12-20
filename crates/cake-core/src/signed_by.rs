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
//! 3. `ssh-keygen -Y verify -n git` over the payload, run by its one exact path [`ssh_keygen`]
//!    (fixed when cake is built: no list, no fallback, never `PATH`). Nothing is written to any
//!    file: the allowed-signers line (the pinned key alone, under its principal) and the signature reach ssh-keygen through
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

/// OpenSSH's own ssh-keygen, on the sealed system volume on macOS and from the openssh-client
/// package on Linux: the one a cake built without baked tools runs (see [`ssh_keygen`]).
pub const SYSTEM_SSH_KEYGEN: &str = "/usr/bin/ssh-keygen";

/// The one ssh-keygen the check runs, fixed when cake is built: in a packaged cake (flake.nix
/// bakes `CAKE_SSH_BIN`, nixpkgs' openssh), the `ssh-keygen` of that same `/nix/store` output;
/// in a build without baked tools, [`SYSTEM_SSH_KEYGEN`]. There is no list and no fallback at
/// run time: if it is not there, no commit verifies.
pub fn ssh_keygen() -> &'static str {
    static PATH: std::sync::LazyLock<String> =
        std::sync::LazyLock::new(|| keygen_beside(crate::pinned_tools::SSH));
    &PATH
}

/// The ssh-keygen beside a baked ssh (`<out>/bin/ssh` gives `<out>/bin/ssh-keygen`), or
/// [`SYSTEM_SSH_KEYGEN`] when none is baked. A baked ssh that is not `<out>/bin/ssh` gives no
/// path at all (the empty string), so the check refuses rather than run another ssh-keygen.
pub fn keygen_beside(ssh: Option<&str>) -> String {
    match ssh {
        None => SYSTEM_SSH_KEYGEN.to_string(),
        Some(s) => match s.strip_suffix("/bin/ssh") {
            Some(out) if !out.is_empty() => format!("{out}/bin/ssh-keygen"),
            _ => String::new(),
        },
    }
}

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
    /// whose fingerprint, computed here, is the pinned one, and [`ssh_keygen`] is there. `home`
    /// is the account's home directory, from the password database.
    pub fn new(home: PathBuf, key: Key) -> Result<Verifier> {
        if !home.is_absolute() {
            bail!("the home directory {} is not an absolute path", home.display());
        }
        if !Path::new(ssh_keygen()).is_file() {
            bail!(
                "no ssh-keygen at {:?} (the signature check runs it by that one path, fixed when cake was built, never from PATH)",
                ssh_keygen()
            );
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

    /// `program` ([`ssh_keygen`]), with nothing of the caller's environment, in `/`.
    fn sealed(&self, program: &Path) -> Result<Command> {
        let mut c = crate::pinned_tools::ssh_keygen_command(program)?;
        c.env_clear()
            .env("HOME", &self.home)
            .env("LANG", "C")
            .env("LC_ALL", "C")
            .current_dir("/")
            .stdin(Stdio::null());
        Ok(c)
    }

    /// Did the pinned key sign commit `sha` of `repo`? `Ok` only when it did, with the tree and
    /// parents its verified bytes name; the error says why not.
    pub fn verify(&self, repo: &Path, sha: &str) -> Result<Signed> {
        self.verify_by(Path::new(ssh_keygen()), repo, sha)
    }

    /// [`Verifier::verify`], running `program` as ssh-keygen. Only [`ssh_keygen`] is ever passed
    /// outside this file's own tests, which pass a stand-in that answers exit 0 with another
    /// line, to show that the answer itself is held to [`good`], not the exit status alone.
    fn verify_by(&self, program: &Path, repo: &Path, sha: &str) -> Result<Signed> {
        use std::os::fd::AsRawFd;
        use std::os::unix::process::CommandExt;
        let raw = raw(repo, sha)?;
        // parsed ONCE: the payload ssh-keygen checks and the tree and parents handed back are
        // read from the same canonical structure, so they can never disagree
        let commit = parse(&raw).map_err(|e| anyhow::anyhow!("{sha}: {e:#}"))?;
        let signature = commit
            .signature
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("{sha}: it carries no signature"))?;
        armor(signature).map_err(|e| anyhow::anyhow!("{sha}: {e:#}"))?;
        let payload = commit.payload.clone();
        let allowed = pipe_of(self.allowed.as_bytes())?;
        let sig = pipe_of(signature.as_bytes())?;
        let (a, s) = (allowed.as_raw_fd(), sig.as_raw_fd());
        let mut c = self.sealed(program)?;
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
                crate::seal::redact(String::from_utf8_lossy(&o.stderr).trim())
            );
        }
        Ok(Signed {
            principal: self.key.principal.clone(),
            fingerprint: self.key.fingerprint.clone(),
            tree: commit.tree,
            parents: commit.parents,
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

/// The tree and parents of commit `sha` in `repo`, from its rehashed bytes ([`raw`]), read
/// through the one canonical parser ([`parse`]): a commit whose header is not in git's own
/// structure has no parts.
pub fn parts(repo: &Path, sha: &str) -> Result<Parts> {
    let c = parse(&raw(repo, sha)?).map_err(|e| anyhow::anyhow!("{sha}: {e:#}"))?;
    Ok(Parts {
        tree: c.tree,
        parents: c.parents,
    })
}

/// A commit object read once, in git's canonical header structure, as git writes it
/// (`commit.c`, `write_commit_tree`, then `sign_commit_to_strbuf`, which appends the signature
/// at the end of the header):
///
/// 1. exactly one `tree <id>`, first;
/// 2. zero or more `parent <id>`, in one run straight after it;
/// 3. exactly one `author …`, then exactly one `committer …`;
/// 4. at most one `encoding …` (git writes it when the message is not UTF-8);
/// 5. zero or more `mergetag …` headers, each with its continuation lines;
/// 6. at most one `change-id <32 letters k-z>`, which jj writes (gitoxide puts it after the
///    standard headers and before the signature it adds); it is payload like any other line, so
///    the signature covers it, and nothing cake trusts is read from it;
/// 7. at most one `gpgsig …` with its continuation lines, last;
/// 8. a blank line, then the message.
///
/// Anything else is refused: a repeated or misplaced header (a `gpgsig` between the parents, a
/// second `tree`, a `parent` after `author`, a `mergetag` after the signature), an unknown header,
/// a `gpgsig-sha256` header, a continuation line on a header that has none, a carriage return in
/// the header, an id that is not 40 lowercase hex digits, or no blank line. Ids are sha1 (the
/// repositories cake reads are sha1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Commit {
    pub tree: String,
    pub parents: Vec<String>,
    /// the `author` and `committer` values, as written
    pub author: String,
    pub committer: String,
    pub encoding: Option<String>,
    /// how many `mergetag` headers it carries
    pub mergetags: usize,
    /// the `gpgsig` header's value, each continuation line without its leading space
    pub signature: Option<String>,
    /// the object without its `gpgsig` header: what the signature covers
    pub payload: Vec<u8>,
    /// the header lines after the parents (author through the last mergetag, no `gpgsig`), each
    /// ending in a newline: [`Commit::payload_on`] puts other parents before them
    after_parents: Vec<u8>,
    /// everything after the blank line
    pub message: Vec<u8>,
}

impl Commit {
    /// The payload this commit would have on `parents` instead of its own: `tree`, those parents,
    /// the rest of its header without the signature, the blank line and the message. On its own
    /// parents it is [`Commit::payload`].
    pub fn payload_on(&self, parents: &[String]) -> Vec<u8> {
        let mut out = format!("tree {}\n", self.tree).into_bytes();
        for p in parents {
            out.extend_from_slice(format!("parent {p}\n").as_bytes());
        }
        out.extend_from_slice(&self.after_parents);
        out.push(b'\n');
        out.extend_from_slice(&self.message);
        out
    }
}

/// One header: its name, its first line's value (no newline), whether it has continuation lines,
/// and where it starts and ends in the object.
struct Header<'a> {
    name: &'a [u8],
    value: &'a [u8],
    continued: bool,
    start: usize,
    end: usize,
}

fn full_id(v: &[u8]) -> Option<String> {
    (v.len() == 40 && v.iter().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        .then(|| String::from_utf8_lossy(v).into_owned())
}

fn text(v: &[u8], what: &str) -> Result<String> {
    if v.is_empty() {
        bail!("its `{what}` header is empty");
    }
    String::from_utf8(v.to_vec()).map_err(|_| anyhow::anyhow!("its `{what}` header is not text"))
}

/// The one parser of a commit object ([`Commit`]). Every reading of a commit's tree, parents or
/// signature in cake goes through it, so the bytes whose signature is checked are the bytes
/// whose tree and parents are trusted.
pub fn parse(raw: &[u8]) -> Result<Commit> {
    let blank = raw
        .windows(2)
        .position(|w| w == b"\n\n")
        .context("it has no blank line after its header")?;
    // the header, each line ending in its newline
    let head_end = blank + 1;
    if raw[..head_end].contains(&b'\r') {
        bail!("its header carries a carriage return");
    }
    let mut headers: Vec<Header<'_>> = vec![];
    let mut at = 0;
    while at < head_end {
        let stop = at + raw[at..head_end].iter().position(|&b| b == b'\n').map_or(head_end - at, |i| i + 1);
        let line = &raw[at..stop - 1];
        if line.first() == Some(&b' ') {
            match headers.last_mut() {
                Some(h) => {
                    h.continued = true;
                    h.end = stop;
                }
                None => bail!("its header starts with a continuation line"),
            }
        } else {
            let Some(sp) = line.iter().position(|&b| b == b' ') else {
                bail!("a header line `{}` has no value", String::from_utf8_lossy(line));
            };
            if sp == 0 {
                bail!("a header line has no name");
            }
            headers.push(Header {
                name: &line[..sp],
                value: &line[sp + 1..],
                continued: false,
                start: at,
                end: stop,
            });
        }
        at = stop;
    }
    let signatures = headers.iter().filter(|h| h.name == b"gpgsig").count();
    if signatures > 1 {
        bail!("it carries {signatures} signature headers");
    }
    let mut h = headers.iter().peekable();
    let single = |h: Option<&Header<'_>>, name: &str| -> Result<String> {
        match h {
            Some(x) if x.name == name.as_bytes() && !x.continued => text(x.value, name),
            Some(x) if x.name == name.as_bytes() => bail!("its `{name}` header has continuation lines"),
            Some(x) => bail!(
                "its header has `{}` where git writes `{name}`",
                String::from_utf8_lossy(x.name)
            ),
            None => bail!("its header ends where git writes `{name}`"),
        }
    };
    let tree = single(h.next(), "tree")?;
    let tree = full_id(tree.as_bytes()).context("its `tree` is not a full commit id")?;
    let mut parents = vec![];
    while let Some(x) = h.peek() {
        if x.name != b"parent" {
            break;
        }
        let p = single(h.next(), "parent")?;
        parents.push(full_id(p.as_bytes()).context("a `parent` is not a full commit id")?);
    }
    let after_start = h.peek().map_or(head_end, |x| x.start);
    let author = single(h.next(), "author")?;
    let committer = single(h.next(), "committer")?;
    let mut encoding = None;
    if h.peek().is_some_and(|x| x.name == b"encoding") {
        encoding = Some(single(h.next(), "encoding")?);
    }
    let mut mergetags = 0;
    while h.peek().is_some_and(|x| x.name == b"mergetag") {
        h.next();
        mergetags += 1;
    }
    if h.peek().is_some_and(|x| x.name == b"change-id") {
        let id = single(h.next(), "change-id")?;
        if id.len() != 32 || !id.bytes().all(|b| (b'k'..=b'z').contains(&b)) {
            bail!("its `change-id` header is not 32 letters k-z, as jj writes it");
        }
    }
    let mut signature = None;
    let mut sig_span = None;
    if let Some(x) = h.peek().copied().filter(|x| x.name == b"gpgsig") {
        let mut sig = x.value.to_vec();
        sig.push(b'\n');
        // each continuation line without its leading space, with its newline
        let mut at = raw[x.start..x.end].iter().position(|&b| b == b'\n').map_or(x.end, |i| x.start + i + 1);
        while at < x.end {
            let stop = at + raw[at..x.end].iter().position(|&b| b == b'\n').map_or(x.end - at, |i| i + 1);
            sig.extend_from_slice(&raw[at + 1..stop]);
            at = stop;
        }
        signature = Some(String::from_utf8(sig).map_err(|_| anyhow::anyhow!("its signature is not text"))?);
        sig_span = Some((x.start, x.end));
        h.next();
    }
    if let Some(x) = h.next() {
        let name = String::from_utf8_lossy(x.name);
        match &*name {
            "gpgsig-sha256" => bail!("it carries a gpgsig-sha256 header, which this check does not read"),
            "tree" | "parent" | "author" | "committer" | "encoding" | "mergetag" | "change-id" | "gpgsig" => {
                bail!("its `{name}` header is out of git's order, or repeated")
            }
            _ => bail!("it carries a header git does not write, `{name}`"),
        }
    }
    let (payload, after_parents) = match sig_span {
        Some((s, e)) => {
            let mut p = raw[..s].to_vec();
            p.extend_from_slice(&raw[e..]);
            (p, raw[after_start..s].to_vec())
        }
        None => (raw.to_vec(), raw[after_start..head_end].to_vec()),
    };
    let c = Commit {
        tree,
        parents,
        author,
        committer,
        encoding,
        mergetags,
        signature,
        payload,
        after_parents,
        message: raw[blank + 2..].to_vec(),
    };
    // the one structure, two ways round: rebuilt from what was parsed, it is the payload
    if c.payload_on(&c.parents) != c.payload {
        bail!("its header does not read back as git's structure");
    }
    Ok(c)
}

/// A raw commit object, split as git splits a signed one: (the payload, the signature), through
/// [`parse`]. Refused: anything [`parse`] refuses, no `gpgsig` header, or a signature that is not
/// an SSH one.
pub fn split(raw: &[u8]) -> Result<(Vec<u8>, String)> {
    let c = parse(raw)?;
    let sig = c.signature.context("it carries no signature")?;
    armor(&sig)?;
    Ok((c.payload, sig))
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

    #[test]
    fn the_ssh_keygen_is_the_one_beside_the_baked_ssh_or_the_systems_and_never_another() {
        assert_eq!(
            keygen_beside(Some("/nix/store/abc-openssh-9.9p1/bin/ssh")),
            "/nix/store/abc-openssh-9.9p1/bin/ssh-keygen"
        );
        assert_eq!(keygen_beside(None), SYSTEM_SSH_KEYGEN);
        // a baked ssh of another shape names no ssh-keygen: the check refuses, it does not guess
        assert_eq!(keygen_beside(Some("/nix/store/abc-openssh/libexec/ssh")), "");
        assert_eq!(keygen_beside(Some("/bin/ssh")), "");
        assert_eq!(keygen_beside(Some("ssh")), "");
    }

    const T: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
    const P1: &str = "1111111111111111111111111111111111111111";
    /// a change id as jj writes it: 32 letters k-z
    const J: &str = "kxyzkxyzkxyzkxyzkxyzkxyzkxyzkxyz";
    const P2: &str = "2222222222222222222222222222222222222222";
    const SIG: &str = "gpgsig -----BEGIN SSH SIGNATURE-----\n AAAA\n -----END SSH SIGNATURE-----\n";

    /// A commit object of these header lines (each ending in a newline) and message `m`.
    fn object(header: &str) -> Vec<u8> {
        format!("{header}\nm\n").into_bytes()
    }

    fn signed() -> String {
        format!("tree {T}\nparent {P1}\nauthor a <a@x> 1 +0000\ncommitter c <c@x> 1 +0000\n{SIG}")
    }

    #[test]
    fn the_signature_is_the_one_gpgsig_header_and_the_payload_is_the_rest() {
        let raw = format!("{}\nmessage\n\ngpgsig in the message\n", signed());
        let (payload, sig) = split(raw.as_bytes()).unwrap();
        assert_eq!(
            String::from_utf8(payload).unwrap(),
            format!("tree {T}\nparent {P1}\nauthor a <a@x> 1 +0000\ncommitter c <c@x> 1 +0000\n\nmessage\n\ngpgsig in the message\n")
        );
        assert_eq!(
            sig,
            "-----BEGIN SSH SIGNATURE-----\nAAAA\n-----END SSH SIGNATURE-----\n"
        );
    }

    #[test]
    fn no_signature_two_a_sha256_one_or_a_gpg_one_is_refused() {
        let base = format!("tree {T}\nauthor a\ncommitter c\n");
        assert!(split(&object(&base)).is_err());
        let two = object(&format!("{base}{SIG}{SIG}"));
        assert!(split(&two).unwrap_err().to_string().contains("2 signature headers"));
        let sha256 = object(&format!("{base}{SIG}gpgsig-sha256 x\n"));
        assert!(split(&sha256).unwrap_err().to_string().contains("gpgsig-sha256"));
        let gpg = object(&format!(
            "{base}gpgsig -----BEGIN PGP SIGNATURE-----\n \n wsBc\n -----END PGP SIGNATURE-----\n"
        ));
        let e = split(&gpg).unwrap_err().to_string();
        assert!(e.contains("not an SSH signature"), "{e}");
    }

    /// Codex's refusal of b645580: a valid signature header moved between two parent headers
    /// leaves the payload (the object without that header) unchanged, so the signature still
    /// verifies, while a reader that stops at the first non-parent line sees one parent. The one
    /// parser refuses every placement git does not write.
    #[test]
    fn a_header_out_of_git_s_order_is_refused() {
        let a = "author a <a@x> 1 +0000\n";
        let c = "committer c <c@x> 1 +0000\n";
        let good = format!("tree {T}\nparent {P1}\nparent {P2}\n{a}{c}{SIG}");
        let parsed = parse(&object(&good)).unwrap();
        assert_eq!(parsed.parents, vec![P1.to_string(), P2.to_string()]);
        for (case, header, says) in [
            ("gpgsig between the parents", format!("tree {T}\nparent {P1}\n{SIG}parent {P2}\n{a}{c}"), "where git writes `author`"),
            ("gpgsig between tree and parent", format!("tree {T}\n{SIG}parent {P1}\n{a}{c}"), "where git writes `author`"),
            ("gpgsig before the committer", format!("tree {T}\n{a}{SIG}{c}"), "where git writes `committer`"),
            ("a second tree", format!("tree {T}\ntree {T}\n{a}{c}{SIG}"), "where git writes `author`"),
            ("a tree after the parents", format!("parent {P1}\ntree {T}\n{a}{c}"), "where git writes `tree`"),
            ("a parent after the author", format!("tree {T}\n{a}parent {P1}\n{c}{SIG}"), "where git writes `committer`"),
            ("a parent after the committer", format!("tree {T}\n{a}{c}parent {P1}\n{SIG}"), "out of git's order"),
            ("a second author", format!("tree {T}\n{a}{a}{c}"), "where git writes `committer`"),
            ("a second committer", format!("tree {T}\n{a}{c}{c}{SIG}"), "out of git's order"),
            ("an unknown header", format!("tree {T}\n{a}{c}x-cake yes\n{SIG}"), "a header git does not write, `x-cake`"),
            ("an unknown header after the signature", format!("tree {T}\n{a}{c}{SIG}x-cake yes\n"), "a header git does not write"),
            ("a mergetag after the signature", format!("tree {T}\n{a}{c}{SIG}mergetag object {P1}\n type commit\n"), "out of git's order"),
            ("encoding after a mergetag", format!("tree {T}\n{a}{c}mergetag object {P1}\nencoding x\n"), "out of git's order"),
            ("two encodings", format!("tree {T}\n{a}{c}encoding x\nencoding y\n"), "out of git's order"),
            ("two change-ids", format!("tree {T}\n{a}{c}change-id {J}\nchange-id {J}\n{SIG}"), "out of git's order"),
            ("a change-id after the signature", format!("tree {T}\n{a}{c}{SIG}change-id {J}\n"), "out of git's order"),
            ("a change-id before a mergetag", format!("tree {T}\n{a}{c}change-id {J}\nmergetag object {P1}\n type commit\n"), "out of git's order"),
            ("a change-id jj does not write", format!("tree {T}\n{a}{c}change-id abc\n{SIG}"), "32 letters k-z"),
            ("a continuation on a parent", format!("tree {T}\nparent {P1}\n more\n{a}{c}"), "continuation lines"),
            ("a continuation first", format!(" x\ntree {T}\n{a}{c}"), "starts with a continuation"),
            ("a short parent id", format!("tree {T}\nparent abc\n{a}{c}"), "not a full commit id"),
            ("an upper-case tree id", format!("tree {}\n{a}{c}", T.to_uppercase()), "not a full commit id"),
            ("no committer", format!("tree {T}\n{a}"), "ends where git writes `committer`"),
        ] {
            let e = format!("{:#}", parse(&object(&header)).unwrap_err());
            assert!(e.contains(says), "{case}: {e}");
        }
        // no blank line after the header: refused, not read to the end
        assert!(parse(format!("tree {T}\n{a}{c}").as_bytes()).is_err());
    }

    #[test]
    fn what_git_writes_is_read_whole() {
        let a = "author a <a@x> 1 +0000\n";
        let c = "committer c <c@x> 1 +0000\n";
        let tag = format!("mergetag object {P1}\n type commit\n tag v1\n \n v1\n");
        let full = format!("tree {T}\nparent {P1}\nparent {P2}\n{a}{c}encoding ISO-8859-1\n{tag}{tag}{SIG}");
        let parsed = parse(&object(&full)).unwrap();
        assert_eq!(parsed.encoding.as_deref(), Some("ISO-8859-1"));
        assert_eq!(parsed.mergetags, 2);
        assert!(parsed.signature.is_some());
        // the payload, rebuilt on other parents, is the same object on those parents
        let moved = parsed.payload_on(&[P2.to_string()]);
        let want = format!("tree {T}\nparent {P2}\n{a}{c}encoding ISO-8859-1\n{tag}{tag}\nm\n");
        assert_eq!(String::from_utf8(moved).unwrap(), want);
        // jj's change-id, between the standard headers and the signature, is read as payload
        let jj = format!("tree {T}\nparent {P1}\n{a}{c}change-id {J}\n{SIG}");
        let parsed = parse(&object(&jj)).unwrap();
        assert_eq!(parsed.parents, vec![P1.to_string()]);
        let want = format!("tree {T}\nparent {P1}\n{a}{c}change-id {J}\n\nm\n");
        assert_eq!(String::from_utf8(parsed.payload.clone()).unwrap(), want);
        // a root commit with no message
        let root = parse(format!("tree {T}\n{a}{c}\n").as_bytes()).unwrap();
        assert!(root.parents.is_empty() && root.message.is_empty() && root.signature.is_none());
    }

    /// A verifier whose ssh-keygen is a stand-in script, and a repository holding one commit
    /// object with a well-formed (but meaningless) SSH signature header.
    fn stand_in(answer: &str, exit: i32) -> (tempfile::TempDir, Verifier, PathBuf, String) {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let program = d.path().join("ssh-keygen");
        std::fs::write(
            &program,
            format!("#!/bin/sh\ncat >/dev/null\nprintf '%s\\n' '{answer}'\nexit {exit}\n"),
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let repo = d.path().join("r.git");
        let ok = Command::new("git")
            .args(["init", "-q", "--bare"])
            .arg(&repo)
            .status()
            .unwrap();
        assert!(ok.success());
        let raw = format!(
            "tree {T}\nauthor a <a@x> 1 +0000\ncommitter a <a@x> 1 +0000\n{SIG}\nm\n"
        );
        let mut c = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["hash-object", "-t", "commit", "-w", "--literally", "--stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        c.stdin.take().unwrap().write_all(raw.as_bytes()).unwrap();
        let sha = String::from_utf8(c.wait_with_output().unwrap().stdout)
            .unwrap()
            .trim()
            .to_string();
        let public = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIPTkNpBbmLH/sBG4oNFWP0VTCLxtLaPRxh+OrXTIQVbk";
        let key = Key {
            principal: "b@example.com".to_string(),
            public: public.to_string(),
            fingerprint: "SHA256:UjassJ0X7kOsmZ5KH0+0GjjbSmJ4iB5Alv+NvimyxPU".to_string(),
        };
        let v = Verifier {
            home: d.path().to_path_buf(),
            allowed: format!("{} {public}\n", key.principal),
            key,
        };
        (d, v, program, sha)
    }

    /// The runtime check of ssh-keygen's answer, in [`Verifier::verify`]'s own path (not the
    /// helper alone): an ssh-keygen that exits 0 but names another key, another principal or
    /// says more is refused. The real ssh-keygen, given the pinned key alone, cannot answer so,
    /// so a stand-in answers; it is [`Verifier::verify_by`], the one body `verify` runs.
    #[test]
    fn an_exit_zero_with_any_answer_but_the_pinned_good_line_is_refused() {
        let (p, fp) = ("b@example.com", "SHA256:UjassJ0X7kOsmZ5KH0+0GjjbSmJ4iB5Alv+NvimyxPU");
        let good_line = format!("Good \"git\" signature for {p} with ED25519 key {fp}");
        // the stand-in itself: the exact line and exit 0 pass, so the refusals below are the
        // answer's, not the stand-in's
        let (_d, v, program, sha) = stand_in(&good_line, 0);
        let s = v.verify_by(&program, &_d.path().join("r.git"), &sha).unwrap();
        assert_eq!(s.tree, T);
        for (answer, exit) in [
            (format!("Good \"git\" signature for {p} with ED25519 key SHA256:i0DbDAYzAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"), 0),
            (format!("Good \"git\" signature for x@example.com with ED25519 key {fp}"), 0),
            (format!("Good \"git\" signature for {p} with RSA key {fp}"), 0),
            (String::new(), 0),
            (good_line.clone(), 1),
        ] {
            let (d, v, program, sha) = stand_in(&answer, exit);
            let e = v.verify_by(&program, &d.path().join("r.git"), &sha).unwrap_err().to_string();
            assert!(e.contains("is not signed by b@example.com"), "{answer:?} {exit}: {e}");
        }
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
    fn base64_is_canonical() {
        assert_eq!(b64_decode("YWJj").unwrap(), b"abc");
        assert_eq!(b64_decode("YWI=").unwrap(), b"ab");
        assert!(b64_decode("YWJ=").is_none(), "stray bits");
        assert!(b64_decode("YW=I").is_none());
        assert_eq!(b64_unpadded(b"ab"), "YWI");
        assert_eq!(b64_unpadded(b"abc"), "YWJj");
    }
}
