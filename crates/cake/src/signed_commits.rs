//! A served branch carries only commits signed by the approver.
//!
//! `cake bake` makes each slice's commit unsigned, so the same wip and plan give the same commit
//! and an order can name it before anyone signs. `cake signed-serve` acts only on Bobby's signed
//! order, so it is the one place the slice's commits are signed: [`sign`] makes each commit cake
//! made on the plan's base again with `git commit-tree -S` under the serving user's own git
//! configuration (his signing key), the same tree, author, committer, dates and message, on the
//! signed copy of its parent. An ssh signature is deterministic, so the same baked commit signs to
//! the same commit every time.
//!
//! [`require_signed`] is the gate before a push: every commit the branch would add on its base
//! must verify as good (`%G?` is `G`). Anything else (unsigned, a bad signature, a key git does
//! not trust, a signing that failed) refuses the push. There is no unsigned fallback.

use std::collections::HashMap;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

fn git(repo: &Path, args: &[&str], env: &[(&str, &str)], input: Option<&str>) -> Result<String> {
    let mut c = Command::new("git");
    c.current_dir(repo)
        .args(args)
        .envs(env.iter().copied())
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = c.spawn().with_context(|| format!("run git {}", args.join(" ")))?;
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
            args.join(" "),
            String::from_utf8_lossy(&o.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
}

/// The commits `tip` adds on `base`, oldest first (parents before children).
fn added(repo: &Path, tip: &str, base: &str) -> Result<Vec<String>> {
    Ok(git(
        repo,
        &["rev-list", "--reverse", "--topo-order", tip, &format!("^{base}")],
        &[],
        None,
    )?
    .lines()
    .map(str::to_string)
    .collect())
}

/// `%G?` of `commit`: `G` is a good signature git trusts.
fn verdict(repo: &Path, commit: &str) -> Result<String> {
    Ok(git(repo, &["log", "-1", "--format=%G?", commit], &[], None)?
        .trim()
        .to_string())
}

/// One commit's parts, from `git cat-file commit`.
struct Parts {
    tree: String,
    parents: Vec<String>,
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

fn parts(repo: &Path, commit: &str) -> Result<Parts> {
    let raw = git(repo, &["cat-file", "commit", commit], &[], None)?;
    let (head, message) = raw
        .split_once("\n\n")
        .map(|(h, m)| (h, m.to_string()))
        .unwrap_or((raw.as_str(), String::new()));
    let (mut tree, mut parents, mut author, mut committer) = (None, vec![], None, None);
    for l in head.lines() {
        if let Some(v) = l.strip_prefix("tree ") {
            tree = Some(v.to_string());
        } else if let Some(v) = l.strip_prefix("parent ") {
            parents.push(v.to_string());
        } else if let Some(v) = l.strip_prefix("author ") {
            author = Some(ident(v)?);
        } else if let Some(v) = l.strip_prefix("committer ") {
            committer = Some(ident(v)?);
        } else if l.starts_with("encoding ") || l.starts_with("mergetag ") {
            bail!("{commit}: a header cake does not copy ({l}); not signed");
        }
    }
    Ok(Parts {
        tree: tree.with_context(|| format!("{commit}: no tree"))?,
        parents,
        author: author.with_context(|| format!("{commit}: no author"))?,
        committer: committer.with_context(|| format!("{commit}: no committer"))?,
        message,
    })
}

/// `tip` with every commit it adds on `base` signed (`git commit-tree -S`, the user's own git
/// signing key): each is made again with its tree, author, committer, dates and message, on the
/// signed copy of its parent. A commit that already verifies (`G`) on unchanged parents is kept.
/// The signed tip; nothing is pushed and no ref moves.
pub fn sign(repo: &Path, tip: &str, base: &str) -> Result<String> {
    let mut made: HashMap<String, String> = HashMap::new();
    let mut last = tip.to_string();
    for c in added(repo, tip, base)? {
        let p = parts(repo, &c)?;
        let parents: Vec<String> = p
            .parents
            .iter()
            .map(|x| made.get(x).cloned().unwrap_or_else(|| x.clone()))
            .collect();
        let signed = if parents == p.parents && verdict(repo, &c)? == "G" {
            c.clone()
        } else {
            let mut args = vec!["commit-tree", "-S", p.tree.as_str()];
            for x in &parents {
                args.extend(["-p", x.as_str()]);
            }
            args.extend(["-F", "-"]);
            let env = [
                ("GIT_AUTHOR_NAME", p.author.0.as_str()),
                ("GIT_AUTHOR_EMAIL", p.author.1.as_str()),
                ("GIT_AUTHOR_DATE", p.author.2.as_str()),
                ("GIT_COMMITTER_NAME", p.committer.0.as_str()),
                ("GIT_COMMITTER_EMAIL", p.committer.1.as_str()),
                ("GIT_COMMITTER_DATE", p.committer.2.as_str()),
            ];
            git(repo, &args, &env, Some(&p.message))
                .with_context(|| format!("sign {c}"))?
                .trim()
                .to_string()
        };
        made.insert(c.clone(), signed.clone());
        last = signed;
    }
    Ok(made.get(tip).cloned().unwrap_or(last))
}

/// Whether `held` (what origin holds) is the signed copy of `baked`: every commit it adds on
/// `base` verifies as signed, and without their signatures they are `baked`'s commits. A commit
/// not in the clone is not.
pub fn is_signed_copy(repo: &Path, held: &str, baked: &str, base: &str) -> bool {
    let present = git(repo, &["cat-file", "-e", &format!("{held}^{{commit}}")], &[], None).is_ok();
    present
        && require_signed(repo, held, base).is_ok()
        && unsigned(repo, held, base).is_ok_and(|u| u == baked)
}

/// `tip` with the signature taken off every commit it adds on `base`: the commit ids those
/// commits have unsigned (computed, nothing written).
fn unsigned(repo: &Path, tip: &str, base: &str) -> Result<String> {
    let mut made: HashMap<String, String> = HashMap::new();
    for c in added(repo, tip, base)? {
        let raw = git(repo, &["cat-file", "commit", &c], &[], None)?;
        let (head, message) = raw.split_once("\n\n").unwrap_or((raw.as_str(), ""));
        let mut out = String::new();
        let mut in_sig = false;
        for l in head.lines() {
            if l.starts_with("gpgsig ") || l.starts_with("gpgsig-sha256 ") {
                in_sig = true;
                continue;
            }
            if in_sig && l.starts_with(' ') {
                continue;
            }
            in_sig = false;
            match l.strip_prefix("parent ") {
                Some(p) => out.push_str(&format!(
                    "parent {}\n",
                    made.get(p).map(String::as_str).unwrap_or(p)
                )),
                None => out.push_str(&format!("{l}\n")),
            }
        }
        out.push('\n');
        out.push_str(message);
        let id = git(repo, &["hash-object", "-t", "commit", "--stdin"], &[], Some(&out))?;
        made.insert(c, id.trim().to_string());
    }
    Ok(made.get(tip).cloned().unwrap_or_else(|| tip.to_string()))
}

/// Refuse unless every commit `tip` adds on `base` verifies as a good signature (`%G?` is `G`).
pub fn require_signed(repo: &Path, tip: &str, base: &str) -> Result<()> {
    let mut bad = vec![];
    for c in added(repo, tip, base)? {
        let v = verdict(repo, &c)?;
        if v != "G" {
            bad.push(format!("{c} ({v})"));
        }
    }
    if !bad.is_empty() {
        bail!(
            "not every commit is signed by the approver (git %G? must be G): {}; not pushed",
            bad.join(", ")
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A repo with `main` (one commit) and two unsigned commits on it, and a throwaway ssh key
    /// that git signs with. `trusted`: whether git's allowed signers name that key.
    fn world(trusted: bool) -> (tempfile::TempDir, std::path::PathBuf, String, String) {
        let d = tempfile::tempdir().unwrap();
        let r = d.path().join("r");
        let key = d.path().join("key");
        let ok = Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-C", "t", "-f"])
            .arg(&key)
            .status()
            .unwrap();
        assert!(ok.success());
        let pubkey = std::fs::read_to_string(key.with_extension("pub")).unwrap();
        let allowed = d.path().join("allowed");
        std::fs::write(&allowed, if trusted { format!("t@t {pubkey}") } else { String::new() })
            .unwrap();
        std::fs::create_dir_all(&r).unwrap();
        let g = |a: &[&str]| git(&r, a, &[], None).unwrap().trim().to_string();
        g(&["init", "-q", "-b", "main"]);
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
        (d, r, base, tip)
    }

    #[test]
    fn an_unsigned_commit_is_refused() {
        let (_d, r, base, tip) = world(true);
        let e = require_signed(&r, &tip, &base).unwrap_err().to_string();
        assert!(e.contains("not pushed") && e.contains(&tip), "{e}");
    }

    #[test]
    fn a_signature_git_does_not_trust_is_refused() {
        let (_d, r, base, tip) = world(false);
        let signed = sign(&r, &tip, &base).unwrap();
        let e = require_signed(&r, &signed, &base).unwrap_err().to_string();
        assert!(e.contains("not pushed"), "{e}");
    }

    #[test]
    fn signing_keeps_tree_parents_identity_and_message_and_is_the_same_each_time() {
        let (_d, r, base, tip) = world(true);
        let signed = sign(&r, &tip, &base).unwrap();
        require_signed(&r, &signed, &base).unwrap();
        assert_ne!(signed, tip);
        assert_eq!(sign(&r, &tip, &base).unwrap(), signed, "deterministic");
        assert_eq!(sign(&r, &signed, &base).unwrap(), signed, "kept once signed");
        assert!(is_signed_copy(&r, &signed, &tip, &base));
        assert!(!is_signed_copy(&r, &tip, &tip, &base), "unsigned is no signed copy");
        assert!(!is_signed_copy(&r, &signed, &base, &base), "of another commit");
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
