//! `signed_by`: only the pinned key's SSH signature over the exact commit passes. Every key here is
//! a throwaway one made in the test's own directory; no real key is read.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use cake_core::signed_by::{Key, Verifier, ssh_keygen};

struct World {
    _d: tempfile::TempDir,
    dir: PathBuf,
    repo: PathBuf,
    tree: String,
}

fn world() -> World {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path().to_path_buf();
    let w = World {
        _d: d,
        repo: dir.join("r.git"),
        dir,
        tree: String::new(),
    };
    w.git_in(&w.dir, &["init", "-q", "--bare", "r.git"], None);
    let tree = w.git(&["mktree"], Some(&b""[..]));
    World { tree, ..w }
}

impl World {
    fn git_in(&self, at: &Path, a: &[&str], input: Option<&[u8]>) -> String {
        // the fixtures' git is whichever the test machine has: only the verifier is pinned, and
        // it runs no git
        let mut c = Command::new("git");
        c.arg("-C")
            .arg(at)
            .args(a)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &self.dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "a")
            .env("GIT_AUTHOR_EMAIL", "a@example.com")
            .env("GIT_COMMITTER_NAME", "a")
            .env("GIT_COMMITTER_EMAIL", "a@example.com")
            .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = c.spawn().unwrap();
        if let Some(i) = input {
            child.stdin.take().unwrap().write_all(i).unwrap();
        }
        let o = child.wait_with_output().unwrap();
        assert!(o.status.success(), "git {a:?}: {}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    }

    fn git(&self, a: &[&str], input: Option<&[u8]>) -> String {
        self.git_in(&self.repo, a, input)
    }

    /// A throwaway ed25519 key: its private key file and its pinned form under `principal`.
    fn key(&self, name: &str, principal: &str) -> (PathBuf, Key) {
        let file = self.dir.join(name);
        let ok = Command::new(ssh_keygen())
            .args(["-q", "-t", "ed25519", "-N", "", "-C", name, "-f"])
            .arg(&file)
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
        let fp = String::from_utf8_lossy(&o.stdout)
            .split_whitespace()
            .nth(1)
            .unwrap()
            .to_string();
        (
            file,
            Key {
                principal: principal.to_string(),
                public: format!("{} {}", w[0], w[1]),
                fingerprint: fp,
            },
        )
    }

    fn unsigned(&self, msg: &str) -> String {
        self.git(&["commit-tree", "-m", msg, &self.tree], None)
    }

    fn signed(&self, key: &Path, msg: &str) -> String {
        self.git(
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
                &self.tree,
            ],
            None,
        )
    }

    /// Write a raw commit object as given, unchecked (`--literally`: git's own checks would
    /// refuse some of the malformed ones before the verifier saw them); its id.
    fn object(&self, raw: &[u8]) -> String {
        self.git(
            &["hash-object", "-t", "commit", "-w", "--literally", "--stdin"],
            Some(raw),
        )
    }

    fn raw(&self, sha: &str) -> String {
        let mut s = self.git(&["cat-file", "commit", sha], None);
        s.push('\n');
        s
    }

    /// The account's home is the test's own directory: no file of the machine's account is read.
    fn verifier(&self, key: Key) -> Verifier {
        Verifier::new(self.dir.clone(), key).unwrap()
    }
}

#[test]
fn bobbys_test_key_passes() {
    let w = world();
    let (file, key) = w.key("bobby", "bobby@example.com");
    let c = w.signed(&file, "one");
    let s = w.verifier(key.clone()).verify(&w.repo, &c).unwrap();
    assert_eq!(s.fingerprint, key.fingerprint);
    assert_eq!(s.principal, "bobby@example.com");
}

#[test]
fn another_ssh_key_fails() {
    let w = world();
    let (_, bobby) = w.key("bobby", "bobby@example.com");
    let (other, _) = w.key("other", "bobby@example.com");
    let c = w.signed(&other, "one");
    let e = w.verifier(bobby).verify(&w.repo, &c).unwrap_err().to_string();
    assert!(e.contains("is not signed by bobby@example.com"), "{e}");
}

#[test]
fn a_github_web_flow_style_signature_fails() {
    let w = world();
    let (_, bobby) = w.key("bobby", "bobby@example.com");
    let v = w.verifier(bobby);
    // a key whose owner claims to be GitHub signed it
    let (github, _) = w.key("web-flow", "noreply@github.com");
    let c = w.signed(&github, "made on github.com");
    assert!(v.verify(&w.repo, &c).is_err());
    // a gpgsig header that is GitHub's kind (an armored PGP signature)
    let base = w.raw(&w.unsigned("made on github.com"));
    let (head, body) = base.split_once("\n\n").unwrap();
    let pgp = format!(
        "{head}\ngpgsig -----BEGIN PGP SIGNATURE-----\n \n wsBcBAABCAAQBQJ\n -----END PGP SIGNATURE-----\n\n{body}"
    );
    let c = w.object(pgp.as_bytes());
    let e = v.verify(&w.repo, &c).unwrap_err().to_string();
    assert!(e.contains("not an SSH signature"), "{e}");
}

#[test]
fn an_unsigned_commit_fails() {
    let w = world();
    let (_, bobby) = w.key("bobby", "bobby@example.com");
    let c = w.unsigned("one");
    let e = w.verifier(bobby).verify(&w.repo, &c).unwrap_err().to_string();
    assert!(e.contains("carries no signature"), "{e}");
}

#[test]
fn a_tampered_payload_fails() {
    let w = world();
    let (file, bobby) = w.key("bobby", "bobby@example.com");
    let v = w.verifier(bobby);
    let good = w.signed(&file, "one");
    v.verify(&w.repo, &good).unwrap();
    // the same signature header over another message: another object, and no good signature
    let tampered = w.raw(&good).replace("\n\none\n", "\n\ntwo\n");
    let c = w.object(tampered.as_bytes());
    assert_ne!(c, good);
    assert!(v.verify(&w.repo, &c).is_err());
}

#[test]
fn a_replace_ref_does_not_stand_in_for_the_commit_named() {
    let w = world();
    let (file, bobby) = w.key("bobby", "bobby@example.com");
    let v = w.verifier(bobby);
    let good = w.signed(&file, "one");
    let plain = w.unsigned("two");
    w.git(&["replace", &plain, &good], None);
    assert!(v.verify(&w.repo, &plain).is_err());
    v.verify(&w.repo, &good).unwrap();
}

#[test]
fn a_pinned_fingerprint_that_is_not_the_keys_is_refused() {
    let w = world();
    let (_, bobby) = w.key("bobby", "bobby@example.com");
    let (_, other) = w.key("other", "bobby@example.com");
    let wrong = Key {
        fingerprint: other.fingerprint,
        ..bobby
    };
    let e = Verifier::new(w.dir.clone(), wrong).unwrap_err().to_string();
    assert!(e.contains("not the pinned fingerprint"), "{e}");
}

#[test]
fn a_home_that_is_not_absolute_is_refused() {
    let w = world();
    let (_, bobby) = w.key("bobby", "bobby@example.com");
    assert!(Verifier::new("home".into(), bobby).is_err());
}

impl World {
    /// `ssh-keygen -Y sign -n <namespace>` of `payload` with `key`: the armored signature.
    fn sign_payload(&self, key: &Path, namespace: &str, payload: &[u8]) -> String {
        let file = self.dir.join(format!("payload-{namespace}"));
        std::fs::write(&file, payload).unwrap();
        // ssh-keygen keeps an existing .sig (it asks before overwriting, and with no answer
        // exits 0), so a second signing would read back the first signature
        let sig = file.with_file_name(format!("payload-{namespace}.sig"));
        let _ = std::fs::remove_file(&sig);
        let ok = Command::new(ssh_keygen())
            .args(["-Y", "sign", "-n", namespace, "-f"])
            .arg(key)
            .arg(&file)
            .output()
            .unwrap();
        assert!(ok.status.success(), "{}", String::from_utf8_lossy(&ok.stderr));
        std::fs::read_to_string(sig).unwrap()
    }

    /// An unsigned commit's raw object with `header` (whole lines, each ending in a newline) put
    /// where git puts a signature: after the committer line. The new commit's id.
    fn with_header(&self, unsigned: &str, header: &str) -> String {
        let raw = self.raw(unsigned);
        let (head, body) = raw.split_once("\n\n").unwrap();
        self.object(format!("{head}\n{header}\n\n{body}").as_bytes())
    }
}

/// `gpgsig ` and the armor's lines as git writes them: each after the first with a leading space.
fn gpgsig(armor: &str) -> String {
    let mut out = String::from("gpgsig ");
    out.push_str(&armor.trim_end().replace('\n', "\n "));
    out.push('\n');
    out
}

/// The pinned key, an unsigned commit and its payload signed by the pinned key under `git`.
fn signed_parts(w: &World) -> (Verifier, String, String) {
    let (file, bobby) = w.key("bobby", "bobby@example.com");
    let v = w.verifier(bobby);
    let c = w.unsigned("one");
    let armor = w.sign_payload(&file, "git", w.raw(&c).as_bytes());
    (v, c, armor)
}

#[test]
fn a_header_spliced_by_hand_as_git_writes_it_passes() {
    // the cases below change one thing of this one, which passes
    let w = world();
    let (v, c, armor) = signed_parts(&w);
    let good = w.with_header(&c, gpgsig(&armor).trim_end_matches('\n'));
    v.verify(&w.repo, &good).unwrap();
}

#[test]
fn a_signature_in_another_namespace_fails() {
    let w = world();
    let (file, bobby) = w.key("bobby", "bobby@example.com");
    let v = w.verifier(bobby);
    let c = w.unsigned("one");
    let armor = w.sign_payload(&file, "file", w.raw(&c).as_bytes());
    let other = w.with_header(&c, gpgsig(&armor).trim_end_matches('\n'));
    assert!(v.verify(&w.repo, &other).is_err());
}

#[test]
fn duplicate_gpgsig_headers_fail() {
    let w = world();
    let (v, c, armor) = signed_parts(&w);
    let one = gpgsig(&armor);
    let two = w.with_header(&c, format!("{one}{one}").trim_end_matches('\n'));
    let e = v.verify(&w.repo, &two).unwrap_err().to_string();
    assert!(e.contains("2 signature headers"), "{e}");
}

#[test]
fn a_gpgsig_sha256_header_fails() {
    let w = world();
    let (v, c, armor) = signed_parts(&w);
    let both = format!("{}gpgsig-sha256 {}", gpgsig(&armor), gpgsig(&armor).trim_start_matches("gpgsig "));
    let made = w.with_header(&c, both.trim_end_matches('\n'));
    let e = v.verify(&w.repo, &made).unwrap_err().to_string();
    assert!(e.contains("gpgsig-sha256"), "{e}");
}

#[test]
fn a_continuation_line_without_its_leading_space_fails() {
    let w = world();
    let (v, c, armor) = signed_parts(&w);
    // the second line of the armor loses its space: git reads it as a header of its own
    let header = gpgsig(&armor).replacen("\n ", "\n", 1);
    let made = w.with_header(&c, header.trim_end_matches('\n'));
    assert!(v.verify(&w.repo, &made).is_err());
}

#[test]
fn a_header_with_crlf_line_ends_fails() {
    let w = world();
    let (v, c, armor) = signed_parts(&w);
    let header = gpgsig(&armor).replace('\n', "\r\n");
    let made = w.with_header(&c, header.trim_end_matches("\r\n"));
    let e = v.verify(&w.repo, &made).unwrap_err().to_string();
    assert!(e.contains("carriage return"), "{e}");
}

#[test]
fn trailing_junk_after_the_end_marker_fails() {
    let w = world();
    let (v, c, armor) = signed_parts(&w);
    let on_the_line = gpgsig(&armor).replace("-----END SSH SIGNATURE-----", "-----END SSH SIGNATURE-----junk");
    let made = w.with_header(&c, on_the_line.trim_end_matches('\n'));
    assert!(v.verify(&w.repo, &made).is_err());
    let a_line_more = format!("{} junk", gpgsig(&armor).trim_end_matches('\n'));
    let made = w.with_header(&c, &a_line_more);
    let e = v.verify(&w.repo, &made).unwrap_err().to_string();
    assert!(e.contains("armor"), "{e}");
}

#[test]
fn a_malformed_or_truncated_armor_block_fails() {
    let w = world();
    let (v, c, armor) = signed_parts(&w);
    let lines: Vec<&str> = armor.trim_end().lines().collect();
    // truncated: the END line is gone
    let truncated = lines[..lines.len() - 1].join("\n");
    let made = w.with_header(&c, gpgsig(&truncated).trim_end_matches('\n'));
    assert!(v.verify(&w.repo, &made).is_err());
    // truncated inside the base64: its last line cut short by one character
    let mut short: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
    let n = short.len() - 2;
    short[n].pop();
    let made = w.with_header(&c, gpgsig(&short.join("\n")).trim_end_matches('\n'));
    assert!(v.verify(&w.repo, &made).is_err());
    // malformed: a character base64 has no place for
    let mut bad: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
    bad[1].replace_range(0..1, "!");
    let made = w.with_header(&c, gpgsig(&bad.join("\n")).trim_end_matches('\n'));
    let e = v.verify(&w.repo, &made).unwrap_err().to_string();
    assert!(e.contains("not base64"), "{e}");
}

impl World {
    /// The loose file object `sha` is kept in, in `objects`.
    fn loose(objects: &Path, sha: &str) -> PathBuf {
        objects.join(&sha[..2]).join(&sha[2..])
    }

    /// Put `with`'s loose file where `sha`'s is: whoever reads the file for `sha` gets `with`.
    fn substitute(objects: &Path, sha: &str, with: &str) {
        let at = World::loose(objects, sha);
        let bytes = std::fs::read(World::loose(objects, with)).unwrap();
        std::fs::remove_file(&at).unwrap();
        std::fs::write(&at, bytes).unwrap();
    }
}

#[test]
fn an_object_whose_bytes_are_another_commits_is_refused() {
    let w = world();
    let (file, bobby) = w.key("bobby", "bobby@example.com");
    let v = w.verifier(bobby);
    let good = w.signed(&file, "one");
    let plain = w.unsigned("two");
    v.verify(&w.repo, &good).unwrap();
    // the file for `plain` now holds the good signed commit: read alone, it would pass
    World::substitute(&w.repo.join("objects"), &plain, &good);
    let e = v.verify(&w.repo, &plain).unwrap_err().to_string();
    assert!(e.contains("hashes to"), "{e}");
    assert!(cake_core::signed_by::parts(&w.repo, &plain).is_err());
    v.verify(&w.repo, &good).unwrap();
}

#[test]
fn an_object_from_an_alternate_is_held_to_its_id_too() {
    let w = world();
    let (file, bobby) = w.key("bobby", "bobby@example.com");
    let v = w.verifier(bobby);
    let good = w.signed(&file, "one");
    let plain = w.unsigned("two");
    // a repository that has no object of its own and borrows the first one's
    w.git_in(&w.dir, &["init", "-q", "--bare", "borrower.git"], None);
    let borrower = w.dir.join("borrower.git");
    std::fs::write(
        borrower.join("objects/info/alternates"),
        format!("{}\n", w.repo.join("objects").display()),
    )
    .unwrap();
    let s = v.verify(&borrower, &good).unwrap();
    assert_eq!(s.tree, w.tree);
    assert!(v.verify(&borrower, &plain).is_err(), "unsigned in the alternate");
    World::substitute(&w.repo.join("objects"), &plain, &good);
    let e = v.verify(&borrower, &plain).unwrap_err().to_string();
    assert!(e.contains("hashes to"), "{e}");
}

#[test]
fn grafts_and_replace_refs_change_neither_the_verdict_nor_the_parents() {
    let w = world();
    let (file, bobby) = w.key("bobby", "bobby@example.com");
    let v = w.verifier(bobby);
    let good = w.signed(&file, "one");
    let plain = w.unsigned("two");
    // git is told `good` stands on `plain`, and that `plain` is `good`
    std::fs::create_dir_all(w.repo.join("info")).unwrap();
    std::fs::write(w.repo.join("info/grafts"), format!("{good} {plain}\n")).unwrap();
    w.git(&["replace", &plain, &good], None);
    let s = v.verify(&w.repo, &good).unwrap();
    assert!(s.parents.is_empty(), "{:?}", s.parents);
    assert!(cake_core::signed_by::parts(&w.repo, &good).unwrap().parents.is_empty());
    let e = v.verify(&w.repo, &plain).unwrap_err().to_string();
    assert!(e.contains("carries no signature"), "{e}");
}

/// A merge of a signed tag keeps the tag in a `mergetag` header, and the tag's own SSH signature
/// sits in that header's continuation lines. That signature is part of what the commit's own
/// signature covers; it is never taken as the commit's signature.
#[test]
fn a_mergetag_header_is_payload_and_its_signature_is_not_the_commits() {
    let w = world();
    let (file, bobby) = w.key("bobby", "bobby@example.com");
    let v = w.verifier(bobby);
    let tagged = w.unsigned("tagged");
    let tag = format!(
        "object {tagged}\ntype commit\ntag v1\ntagger a <a@example.com> 1700000000 +0000\n\nv1\n"
    );
    let tag_sig = w.sign_payload(&file, "git", tag.as_bytes());
    let mergetag = format!(
        "mergetag {}",
        format!("{tag}{}", tag_sig.trim_end()).trim_end().replace('\n', "\n ")
    );
    // a mergetag whose tag Bobby's key signed, and no gpgsig of the commit's own
    let merge = w.with_header(&w.unsigned("merge"), &mergetag);
    assert!(w.raw(&merge).contains("\n -----BEGIN SSH SIGNATURE-----\n"));
    let e = v.verify(&w.repo, &merge).unwrap_err().to_string();
    assert!(e.contains("carries no signature"), "{e}");
    // the same commit signed by the pinned key over its whole header, the mergetag included
    let armor = w.sign_payload(&file, "git", w.raw(&merge).as_bytes());
    let signed = w.with_header(&merge, gpgsig(&armor).trim_end_matches('\n'));
    v.verify(&w.repo, &signed).unwrap();
    // and a signature over the commit without its mergetag does not cover the one with it
    let bare = w.unsigned("merge");
    let armor = w.sign_payload(&file, "git", w.raw(&bare).as_bytes());
    let moved = w.with_header(&merge, gpgsig(&armor).trim_end_matches('\n'));
    assert!(v.verify(&w.repo, &moved).is_err());
}

impl World {
    /// A commit of `lines` (header lines, no newlines) and a message, signed by `key` over all of
    /// it, with the `gpgsig` header put in before line `at`: its id. Moving the header leaves
    /// what it signs the same, so only the verifier's reading of git's order can tell.
    fn signed_at(&self, key: &Path, lines: &[String], at: usize) -> String {
        let msg = "on two parents\n";
        let join = |ls: &[String]| ls.iter().map(|l| format!("{l}\n")).collect::<String>();
        let armor = self.sign_payload(key, "git", format!("{}\n{msg}", join(lines)).as_bytes());
        let mut with = lines.to_vec();
        with.insert(at, gpgsig(&armor).trim_end_matches('\n').to_string());
        self.object(format!("{}\n{msg}", join(&with)).as_bytes())
    }
}

/// Codex's finding on b645580: the signature is over the object without its `gpgsig` header, so
/// a header put between the parents (or a header git never writes) kept a good signature while
/// the tree and parents were read from elsewhere. Each is refused; the same bytes in git's own
/// order pass, with both parents.
#[test]
fn a_good_signature_on_a_header_out_of_gits_order_is_refused() {
    let w = world();
    let (file, bobby) = w.key("bobby", "bobby@example.com");
    let v = w.verifier(bobby);
    let (p1, p2) = (w.unsigned("p1"), w.unsigned("p2"));
    let raw = w.raw(&p1);
    let line = |name: &str| {
        raw.lines()
            .find(|l| l.starts_with(&format!("{name} ")))
            .unwrap()
            .to_string()
    };
    let (tree, author, committer) = (line("tree"), line("author"), line("committer"));
    let (a, b) = (format!("parent {p1}"), format!("parent {p2}"));
    let git_order = vec![tree.clone(), a.clone(), b.clone(), author.clone(), committer.clone()];
    let good = w.signed_at(&file, &git_order, git_order.len());
    let s = v.verify(&w.repo, &good).unwrap();
    assert_eq!(s.parents, vec![p1.clone(), p2.clone()]);
    // the gpgsig header between the parents
    let between = w.signed_at(&file, &git_order, 2);
    assert!(v.verify(&w.repo, &between).is_err(), "gpgsig between the parents");
    let cases: Vec<(&str, Vec<String>)> = vec![
        ("a second tree", vec![tree.clone(), tree.clone(), a.clone(), author.clone(), committer.clone()]),
        ("a parent after author", vec![tree.clone(), a.clone(), author.clone(), b.clone(), committer.clone()]),
        ("an unknown header", vec![tree.clone(), a.clone(), author.clone(), committer.clone(), "x-cake yes".into()]),
        ("a second committer", vec![tree.clone(), a.clone(), author.clone(), committer.clone(), committer.clone()]),
    ];
    for (what, lines) in cases {
        let c = w.signed_at(&file, &lines, lines.len());
        assert!(v.verify(&w.repo, &c).is_err(), "{what}");
    }
}
