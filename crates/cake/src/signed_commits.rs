//! A served branch carries only commits signed by the approver.
//!
//! `cake bake` makes each slice's commit unsigned, so the same wip and plan give the same commit
//! and an order can name it before anyone signs. `cake signed-serve` acts only on Bobby's signed
//! order, so it is the one place the slice's commits are signed: [`sign`] makes each commit cake
//! made on the plan's base again with `git commit-tree -S` (his own signing key, ssh by
//! `signed_by::ssh_keygen()`), the same tree, author, committer, dates and message, on the signed
//! copy of its parent. An ssh signature is deterministic, so the same baked commit signs to the
//! same commit every time.
//!
//! [`require_signed`] is the gate before a push: every commit the branch would add on its base
//! must verify by cake's own check (`cake_core::signed_by`: the rehashed object, Bobby's pinned
//! key alone), never git's `%G?` (which trusts whatever allowed-signers file the ambient
//! configuration names). Anything else (unsigned, a bad signature, another key, a signing that
//! failed) refuses the push. There is no unsigned fallback. Every commit's parts are read from
//! its own rehashed bytes, never from git's view of it (grafts, replace refs).

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use cake_core::signed_by::{self, Verifier};

/// The pinned git in `repo`, sealed (`cake_core::pinned_tools::sealed_git`): the caller's
/// environment cleared, then only the account's `HOME` (from the password database),
/// `PATH=/usr/bin:/bin`, the C locale, no system or global configuration, no prompt, no
/// replacement objects. The repository's own configuration is the only one git reads, and
/// `git_guard::args` is carried over it (no hooks, fsmonitor or signing key command; https alone).
fn sealed(repo: &Path) -> Result<Command> {
    // the repository's own configuration checked first (`git_guard::checked_git`)
    let mut c = cake_core::git_guard::checked_git(repo, &crate::cli::account_home()?)?;
    c.current_dir(repo);
    Ok(c)
}

fn git(repo: &Path, args: &[&str], env: &[(&str, &str)], input: Option<&str>) -> Result<String> {
    let mut c = sealed(repo)?;
    c.args(args)
        .envs(env.iter().copied())
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = c
        .spawn()
        .with_context(|| format!("run git {}", cake_core::seal::redact(&args.join(" "))))?;
    if let Some(i) = input {
        child
            .stdin
            .take()
            .context("git stdin")?
            .write_all(i.as_bytes())?;
    }
    let o = child.wait_with_output()?;
    if !o.status.success() {
        bail!(
            "git {}: {}",
            cake_core::seal::redact(&args.join(" ")),
            cake_core::seal::redact(String::from_utf8_lossy(&o.stderr).trim())
        );
    }
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
}

/// `rev` as the full id of the commit it names, or an error.
fn commit_of(repo: &Path, rev: &str) -> Result<String> {
    if rev.is_empty() || rev.starts_with('-') {
        bail!("`{rev}` is not a commit name");
    }
    let id = git(
        repo,
        &["rev-parse", "--verify", "-q", &format!("{rev}^{{commit}}")],
        &[],
        None,
    )
    .with_context(|| format!("{rev} is not a commit here"))?
    .trim()
    .to_string();
    if !cake_core::trunk::is_commit_id(&id) {
        bail!("{rev} is not a commit here");
    }
    Ok(id)
}

/// The commits `tip` adds on `base`, oldest first (parents before children), as git lists them
/// with no replacement objects and no grafts, then held to [`chain`]. Both ends are full commit
/// ids first, so two names of one commit add nothing.
fn added(repo: &Path, tip: &str, base: &str) -> Result<Vec<String>> {
    let (tip, base) = (commit_of(repo, tip)?, commit_of(repo, base)?);
    let list: Vec<String> = git(
        repo,
        &[
            "--no-replace-objects",
            "rev-list",
            "--reverse",
            "--topo-order",
            &tip,
            &format!("^{base}"),
        ],
        &[("GIT_NO_REPLACE_OBJECTS", "1"), ("GIT_GRAFT_FILE", "/dev/null")],
        None,
    )?
    .lines()
    .map(str::to_string)
    .collect();
    chain(&list, &tip, &base, |c| Ok(signed_by::parts(repo, c)?.parents))
}

/// git's list, held to the commits' own rehashed bytes (`parents_of`): it is one closed chain
/// from `base` to `tip`, or an error. Empty only when `tip` is `base`; otherwise `tip` is in it,
/// every parent of a listed commit is `base` or another listed commit (no commit of the branch
/// can be left out of the list, and so out of the check), no listed commit is a root (each
/// stands, down some path, on `base`), and every listed commit is `tip` or below it.
fn chain(
    list: &[String],
    tip: &str,
    base: &str,
    parents_of: impl Fn(&str) -> Result<Vec<String>>,
) -> Result<Vec<String>> {
    if tip == base {
        if !list.is_empty() {
            bail!("{tip} is the base, yet git lists {} commit(s) on it; not pushed", list.len());
        }
        return Ok(vec![]);
    }
    if list.is_empty() {
        bail!("{tip} adds nothing on {base} (git lists no commit), yet it is not the base; not pushed");
    }
    let listed: HashSet<&str> = list.iter().map(String::as_str).collect();
    if listed.len() != list.len() {
        bail!("git lists a commit twice between {base} and {tip}; not pushed");
    }
    if !listed.contains(tip) {
        bail!("git's list of what {tip} adds on {base} leaves out {tip} itself; not pushed");
    }
    if list.last().map(String::as_str) != Some(tip) {
        bail!("git's list of what {tip} adds on {base} does not end at {tip}; not pushed");
    }
    let mut parents: HashMap<&str, Vec<String>> = HashMap::new();
    for c in list {
        let ps = parents_of(c)?;
        if ps.is_empty() {
            bail!("{c} is a root: it does not stand on the base {base}; not pushed");
        }
        for p in &ps {
            if p != base && !listed.contains(p.as_str()) {
                bail!(
                    "{c} stands on {p}, which is neither the base {base} nor a commit of the branch; not pushed"
                );
            }
            // parents before children: each listed parent was read already
            if p != base && !parents.contains_key(p.as_str()) {
                bail!("git lists {c} before its parent {p}; not pushed");
            }
        }
        parents.insert(c.as_str(), ps);
    }
    let mut seen: HashSet<&str> = HashSet::new();
    let mut todo = vec![tip];
    while let Some(c) = todo.pop() {
        if c == base || !seen.insert(c) {
            continue;
        }
        todo.extend(parents.get(c).into_iter().flatten().map(String::as_str));
    }
    if let Some(c) = list.iter().find(|c| !seen.contains(c.as_str())) {
        bail!("git lists {c}, which is not below {tip}; not pushed");
    }
    Ok(list.to_vec())
}

/// One commit's parts, from its rehashed bytes read once in git's own header order
/// (`signed_by::parse`).
struct Parts {
    commit: signed_by::Commit,
    /// (name, email, date) of the author and of the committer
    author: (String, String, String),
    committer: (String, String, String),
    message: String,
}

/// `Name <email> 1700000000 +0000` as (name, email, "1700000000 +0000").
fn ident(line: &str) -> Result<(String, String, String)> {
    let (name, rest) = line
        .split_once(" <")
        .with_context(|| format!("not an identity: {line:?}"))?;
    let (email, date) = rest
        .split_once("> ")
        .with_context(|| format!("not an identity: {line:?}"))?;
    Ok((name.to_string(), email.to_string(), date.to_string()))
}

/// The commit `commit`, read in-process, rehashed to its id and parsed once.
fn commit(repo: &Path, commit: &str) -> Result<signed_by::Commit> {
    signed_by::parse(&signed_by::raw(repo, commit)?).with_context(|| format!("{commit}"))
}

fn parts(repo: &Path, id: &str) -> Result<Parts> {
    let c = commit(repo, id)?;
    if c.encoding.is_some() || c.mergetags > 0 {
        bail!("{id}: a header cake does not copy (encoding or mergetag); not signed");
    }
    let message = String::from_utf8(c.message.clone())
        .with_context(|| format!("{id}: the message is not text; not signed"))?;
    Ok(Parts {
        author: ident(&c.author)?,
        committer: ident(&c.committer)?,
        message,
        commit: c,
    })
}

/// `tip` with every commit it adds on `base` signed (`git commit-tree -S`, the user's own git
/// signing key, ssh by `signed_by::ssh_keygen()`): each is made again with its tree, author,
/// committer, dates and message, on the signed copy of its parent, and must come out verified by
/// `check` (Bobby's pinned key, over its rehashed bytes) with that tree and those parents. A
/// commit that `check` already verifies, on unchanged parents, is kept. The signed tip; nothing
/// is pushed and no ref moves.
pub fn sign(check: &Verifier, repo: &Path, tip: &str, base: &str) -> Result<String> {
    // a signing runs programs the repository's configuration could name: refused before any git
    // runs (`gpg.program`, `gpg.ssh.defaultKeyCommand`, a hooks path, an include, ...); the
    // format, program and key command are also given as `-c` (`git_signing_args`, `sealed`)
    cake_core::git_guard::check_caller_repo(repo, &crate::cli::account_home()?)?;
    let mut made: HashMap<String, String> = HashMap::new();
    let list = added(repo, tip, base)?;
    let Some(top) = list.last().cloned() else {
        return Ok(tip.to_string());
    };
    // the format and program are fixed (`git_signing_args`); the key and identity are the user's
    // own, read alone (`signing_identity_args`); the global configuration plays no other part
    let mut signing = crate::approvers::git_signing_args();
    signing.extend(cake_core::pinned_tools::signing_identity_args(
        repo,
        &crate::cli::account_home()?,
    )?);
    // the agent, if any, reaches the signing call alone
    let sock = cake_core::pinned_tools::ssh_auth_sock();
    let sock = sock.as_ref().and_then(|(_, s)| s.to_str());
    for c in &list {
        let p = parts(repo, c)?;
        let parents: Vec<String> = p
            .commit
            .parents
            .iter()
            .map(|x| made.get(x).cloned().unwrap_or_else(|| x.clone()))
            .collect();
        let signed = if parents == p.commit.parents && check.verify(repo, c).is_ok() {
            c.clone()
        } else {
            let mut args: Vec<&str> = signing.iter().map(String::as_str).collect();
            args.extend(["commit-tree", "-S", p.commit.tree.as_str()]);
            for x in &parents {
                args.extend(["-p", x.as_str()]);
            }
            args.extend(["-F", "-"]);
            let mut env = vec![
                ("GIT_AUTHOR_NAME", p.author.0.as_str()),
                ("GIT_AUTHOR_EMAIL", p.author.1.as_str()),
                ("GIT_AUTHOR_DATE", p.author.2.as_str()),
                ("GIT_COMMITTER_NAME", p.committer.0.as_str()),
                ("GIT_COMMITTER_EMAIL", p.committer.1.as_str()),
                ("GIT_COMMITTER_DATE", p.committer.2.as_str()),
            ];
            if let Some(sock) = sock {
                env.push(("SSH_AUTH_SOCK", sock));
            }
            let new = git(repo, &args, &env, Some(&p.message))
                .with_context(|| format!("sign {c}"))?
                .trim()
                .to_string();
            // what git made, by cake's own check: the pinned key signed exactly these bytes, and
            // they hold the tree on the parents asked for
            let got = check
                .verify(repo, &new)
                .with_context(|| format!("signing {c} made {new}, which the pinned key did not sign; not signed"))?;
            if got.tree != p.commit.tree || got.parents != parents {
                bail!("signing {c} made {new}, which does not hold its tree on its parents; not signed");
            }
            new
        };
        made.insert(c.clone(), signed);
    }
    made.get(&top)
        .cloned()
        .with_context(|| format!("signing {tip} on {base} made no signed tip; not signed"))
}

/// Whether `held` (what origin holds) is the signed copy of `baked`: every commit it adds on
/// `base` verifies by `check`, and without their signatures they are `baked`'s commits. A commit
/// not in the clone is not.
pub fn is_signed_copy(check: &Verifier, repo: &Path, held: &str, baked: &str, base: &str) -> bool {
    signed_by::raw(repo, held).is_ok()
        && require_signed(check, repo, held, base).is_ok()
        && unsigned(repo, held, base).is_ok_and(|u| u == baked)
}

/// `tip` with the signature taken off every commit it adds on `base`: the commit ids those
/// commits have unsigned (each one's payload, `signed_by::Commit::payload_on` the unsigned
/// parents, rehashed in-process; nothing written).
fn unsigned(repo: &Path, tip: &str, base: &str) -> Result<String> {
    let mut made: HashMap<String, String> = HashMap::new();
    let list = added(repo, tip, base)?;
    let Some(top) = list.last().cloned() else {
        return Ok(tip.to_string());
    };
    for c in list {
        let k = commit(repo, &c)?;
        let parents: Vec<String> = k
            .parents
            .iter()
            .map(|p| made.get(p).cloned().unwrap_or_else(|| p.clone()))
            .collect();
        made.insert(c, signed_by::commit_id(&k.payload_on(&parents))?);
    }
    made.get(&top)
        .cloned()
        .with_context(|| format!("{tip} on {base}: no unsigned tip"))
}

/// Refuse unless every commit `tip` adds on `base` verifies by `check`: Bobby's pinned key signed
/// its rehashed bytes. The list is [`added`]'s: one closed chain from `base` to `tip`.
pub fn require_signed(check: &Verifier, repo: &Path, tip: &str, base: &str) -> Result<()> {
    let mut bad = vec![];
    for c in added(repo, tip, base)? {
        if let Err(e) = check.verify(repo, &c) {
            bad.push(format!("{c} ({e:#})"));
        }
    }
    if !bad.is_empty() {
        bail!(
            "not every commit is signed by the approver's pinned key: {}; not pushed",
            bad.join(", ")
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A throwaway ed25519 key at `key` (its `.pub` beside it), and the check that pins it.
    fn keyed(dir: &Path, key: &Path) -> Verifier {
        let ok = Command::new(signed_by::ssh_keygen())
            .args(["-q", "-t", "ed25519", "-N", "", "-C", "t", "-f"])
            .arg(key)
            .status()
            .unwrap();
        assert!(ok.success());
        let pubkey = std::fs::read_to_string(key.with_extension("pub")).unwrap();
        let w: Vec<&str> = pubkey.split_whitespace().collect();
        let k = signed_by::Key {
            principal: "t@t".to_string(),
            public: format!("{} {}", w[0], w[1]),
            fingerprint: signed_by::fingerprint(w[1]).unwrap(),
        };
        Verifier::new(dir.to_path_buf(), k).unwrap()
    }

    /// A repo with `main` (one commit) and two unsigned commits on it, and a throwaway ssh key
    /// that git signs with. `pinned`: whether the check pins that key (else another throwaway
    /// key). git's own allowed-signers file always names the signing key, so a refusal can only
    /// be cake's own check.
    fn world(pinned: bool) -> (tempfile::TempDir, std::path::PathBuf, String, String, Verifier) {
        let d = tempfile::tempdir().unwrap();
        let r = d.path().join("r");
        let key = d.path().join("key");
        let mine = keyed(d.path(), &key);
        let other = keyed(d.path(), &d.path().join("other"));
        let pubkey = std::fs::read_to_string(key.with_extension("pub")).unwrap();
        let allowed = d.path().join("allowed");
        std::fs::write(&allowed, format!("t@t {pubkey}")).unwrap();
        std::fs::create_dir_all(&r).unwrap();
        let g = |a: &[&str]| git(&r, a, &[], None).unwrap().trim().to_string();
        // cake checks a repository before its git runs there, so the repository is made first.
        let init = std::process::Command::new("git")
            .args(["init", "-q", "-b", "main"])
            .arg(&r)
            .output()
            .unwrap();
        assert!(init.status.success(), "git init: {}", String::from_utf8_lossy(&init.stderr));
        for (k, v) in [
            ("user.name", "t"),
            ("user.email", "t@t"),
            ("commit.gpgsign", "false"),
            ("gpg.format", "ssh"),
            ("user.signingkey", key.to_str().unwrap()),
            ("gpg.ssh.allowedSignersFile", allowed.to_str().unwrap()),
        ] {
            g(&["config", k, v]);
        }
        g(&["commit", "-q", "--allow-empty", "-m", "base"]);
        let base = g(&["rev-parse", "HEAD"]);
        g(&["commit", "-q", "--allow-empty", "-m", "one\n\nbody"]);
        g(&["commit", "-q", "--allow-empty", "-m", "two"]);
        let tip = g(&["rev-parse", "HEAD"]);
        (d, r, base, tip, if pinned { mine } else { other })
    }

    #[test]
    fn an_unsigned_commit_is_refused() {
        let (_d, r, base, tip, check) = world(true);
        let e = require_signed(&check, &r, &tip, &base).unwrap_err().to_string();
        assert!(e.contains("not pushed") && e.contains(&tip), "{e}");
    }

    #[test]
    fn a_signature_by_a_key_git_trusts_but_cake_does_not_pin_is_refused() {
        let (_d, r, base, tip, check) = world(false);
        // signing checks what git made: git signs with a key the check does not pin
        let e = format!("{:#}", sign(&check, &r, &tip, &base).unwrap_err());
        assert!(e.contains("which the pinned key did not sign; not signed"), "{e}");
        // git signs them all the same, and git's own configuration trusts the result; cake's
        // check does not
        let g = |a: &[&str], m: Option<&str>| git(&r, a, &[], m).unwrap().trim().to_string();
        let tree = g(&["rev-parse", &format!("{tip}^{{tree}}")], None);
        let one = g(&["commit-tree", "-S", &tree, "-p", &base, "-F", "-"], Some("one"));
        let signed = g(&["commit-tree", "-S", &tree, "-p", &one, "-F", "-"], Some("two"));
        let seen = g(&["log", "--format=%G?", &signed, &format!("^{base}")], None);
        assert_eq!(seen, "G\nG", "git's own configuration trusts both");
        let e = require_signed(&check, &r, &signed, &base).unwrap_err().to_string();
        assert!(e.contains("not pushed") && e.contains(&one) && e.contains(&signed), "{e}");
        assert!(!is_signed_copy(&check, &r, &signed, &tip, &base));
    }

    /// git's list of what a branch adds, held to the commits' own parents: `b` on `a` on base.
    fn line(c: &str) -> Result<Vec<String>> {
        Ok(vec![match c {
            "a" => "base",
            "b" => "a",
            "c" => "b",
            "x" => "base",
            _ => "elsewhere",
        }
        .to_string()])
    }

    fn listed(l: &[&str]) -> Vec<String> {
        l.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_list_that_is_one_closed_chain_from_base_to_tip_is_taken() {
        assert_eq!(chain(&listed(&["a", "b"]), "b", "base", line).unwrap(), listed(&["a", "b"]));
        assert!(chain(&[], "base", "base", line).unwrap().is_empty(), "the tip is the base");
    }

    #[test]
    fn an_empty_list_for_a_tip_that_is_not_the_base_is_refused() {
        let e = format!("{:#}", chain(&[], "b", "base", line).unwrap_err());
        assert!(e.contains("adds nothing on base") && e.contains("not pushed"), "{e}");
    }

    #[test]
    fn a_list_that_leaves_out_the_tip_is_refused() {
        // `a` alone verifies on base; the tip `b` is never checked unless the list has it
        let e = format!("{:#}", chain(&listed(&["a"]), "b", "base", line).unwrap_err());
        assert!(e.contains("leaves out b itself"), "{e}");
    }

    #[test]
    fn a_list_that_is_not_one_chain_from_base_to_tip_is_refused() {
        let cases: &[(&[&str], &str, &str)] = &[
            (&["a", "b", "x"], "b", "does not end at b"),
            (&["a", "x", "b"], "b", "which is not below b"),
            (&["b", "a"], "a", "before its parent a"),
            (&["a", "c", "b"], "b", "before its parent b"),
            (&["a", "a", "b"], "b", "a commit twice"),
            (&["b", "c"], "c", "neither the base"),
            (&["a", "z"], "z", "neither the base"),
        ];
        for (l, tip, says) in cases {
            let e = format!("{:#}", chain(&listed(l), tip, "base", line).unwrap_err());
            assert!(e.contains(says), "{l:?} to {tip}: {e}");
        }
        let root = |c: &str| -> Result<Vec<String>> {
            Ok(if c == "r" { vec![] } else { vec!["r".to_string()] })
        };
        let e = format!("{:#}", chain(&listed(&["r", "s"]), "s", "base", root).unwrap_err());
        assert!(e.contains("r is a root"), "{e}");
    }

    #[test]
    fn a_tip_below_the_base_or_beside_it_is_refused_not_passed_as_nothing_to_check() {
        let (_d, r, base, tip, check) = world(true);
        let g = |a: &[&str]| git(&r, a, &[], None).unwrap().trim().to_string();
        // the base is above the tip: git lists nothing, which is no proof the tip is signed
        let e = format!("{:#}", require_signed(&check, &r, &base, &tip).unwrap_err());
        assert!(e.contains("adds nothing on"), "{e}");
        assert!(sign(&check, &r, &base, &tip).is_err());
        // an unsigned root beside the base: no parent at all, so none is checked against it
        g(&["checkout", "-q", "--orphan", "beside"]);
        g(&["commit", "-q", "--allow-empty", "-m", "beside"]);
        let beside = g(&["rev-parse", "HEAD"]);
        let e = format!("{:#}", require_signed(&check, &r, &beside, &base).unwrap_err());
        assert!(e.contains("is a root"), "{e}");
        // two names of one commit add nothing, and that is fine
        require_signed(&check, &r, &base, &base).unwrap();
        g(&["branch", "-f", "same", &base]);
        require_signed(&check, &r, "same", &base).unwrap();
    }

    #[test]
    fn a_graft_or_a_replace_ref_cannot_hide_an_unsigned_commit_from_the_check() {
        let (_d, r, base, _tip, check) = world(true);
        let g = |a: &[&str]| git(&r, a, &[], None).unwrap().trim().to_string();
        // base <- hidden (unsigned) <- one <- two, with one and two signed by the pinned key.
        g(&["checkout", "-q", "--detach", &base]);
        g(&["commit", "-q", "--allow-empty", "-m", "hidden"]);
        let hidden = g(&["rev-parse", "HEAD"]);
        g(&["commit", "-q", "--allow-empty", "-m", "one"]);
        g(&["commit", "-q", "--allow-empty", "-m", "two"]);
        let top = g(&["rev-parse", "HEAD"]);
        let signed = sign(&check, &r, &top, &hidden).unwrap();
        require_signed(&check, &r, &signed, &hidden).unwrap();
        assert!(require_signed(&check, &r, &signed, &base).is_err(), "hidden is unsigned");
        let one = g(&["rev-list", "--reverse", &signed, &format!("^{hidden}")]);
        let one = one.lines().next().unwrap().to_string();
        let raw = String::from_utf8(signed_by::raw(&r, &one).unwrap()).unwrap();
        // git is told `one` stands on `base` by a graft: cake runs no git under one at all.
        std::fs::create_dir_all(r.join(".git/info")).unwrap();
        std::fs::write(r.join(".git/info/grafts"), format!("{one} {base}\n")).unwrap();
        let e = format!("{:#}", require_signed(&check, &r, &signed, &base).unwrap_err());
        assert!(e.contains("info/grafts") && e.contains("nothing was run"), "{e}");
        std::fs::remove_file(r.join(".git/info/grafts")).unwrap();
        // and by a replace ref to a copy of `one` that names `base` as its parent, made by the
        // test's own git.
        let copy = raw.replacen(&format!("parent {hidden}"), &format!("parent {base}"), 1);
        let mut c = Command::new("git");
        c.current_dir(&r)
            .args(["hash-object", "-w", "-t", "commit", "--literally", "--stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        let mut child = c.spawn().unwrap();
        child.stdin.take().unwrap().write_all(copy.as_bytes()).unwrap();
        let copy = String::from_utf8(child.wait_with_output().unwrap().stdout)
            .unwrap()
            .trim()
            .to_string();
        let rep = Command::new("git").current_dir(&r).args(["replace", "-f", &one, &copy]).output().unwrap();
        assert!(rep.status.success(), "git replace: {}", String::from_utf8_lossy(&rep.stderr));
        // git's own view, as an unsealed git sees it (the sealed one reads no replace refs)
        let seen = Command::new("git")
            .current_dir(&r)
            .args(["rev-list", &signed, &format!("^{base}")])
            .output()
            .unwrap();
        let seen = String::from_utf8(seen.stdout).unwrap();
        assert!(!seen.contains(&hidden), "git's own view hides it: {seen}");
        let e = require_signed(&check, &r, &signed, &base).unwrap_err().to_string();
        assert!(e.contains(&hidden) && e.contains("not pushed"), "{e}");
    }

    #[test]
    fn signing_keeps_tree_parents_identity_and_message_and_is_the_same_each_time() {
        let (_d, r, base, tip, check) = world(true);
        let signed = sign(&check, &r, &tip, &base).unwrap();
        require_signed(&check, &r, &signed, &base).unwrap();
        assert_ne!(signed, tip);
        assert_eq!(sign(&check, &r, &tip, &base).unwrap(), signed, "deterministic");
        assert_eq!(sign(&check, &r, &signed, &base).unwrap(), signed, "kept once signed");
        assert!(is_signed_copy(&check, &r, &signed, &tip, &base));
        assert!(!is_signed_copy(&check, &r, &tip, &tip, &base), "unsigned is no signed copy");
        assert!(!is_signed_copy(&check, &r, &signed, &base, &base), "of another commit");
        let show = |c: &str, f: &str| {
            git(&r, &["log", &format!("--format={f}"), c, &format!("^{base}")], &[], None).unwrap()
        };
        for f in ["%T", "%an %ae %ad", "%cn %ce %cd", "%B"] {
            assert_eq!(show(&tip, f), show(&signed, f), "{f}");
        }
        let first = git(&r, &["rev-list", "--max-parents=0", &signed], &[], None).unwrap();
        assert_eq!(first.trim(), base, "on the same base");
    }
}
