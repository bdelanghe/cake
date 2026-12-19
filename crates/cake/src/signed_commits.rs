//! A served branch carries only commits signed by the approver.
//!
//! `cake bake` makes each slice's commit unsigned, so the same wip and plan give the same commit
//! and an order can name it before anyone signs. `cake signed-serve` acts only on Bobby's signed
//! order, so it is the one place the slice's commits are signed: [`sign`] makes each commit cake
//! made on the plan's base again with `git commit-tree -S` (his own signing key, ssh by
//! `signed_by::SSH_KEYGEN`), the same tree, author, committer, dates and message, on the signed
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
use std::process::Stdio;

use anyhow::{Context, Result, bail};
use cake_core::signed_by::{self, Verifier};

/// The pinned git in `repo`, sealed as a landing's is: the caller's environment cleared, then
/// only `cake_core::pinned_tools::git_env` (the account's `HOME` from the password database,
/// `PATH=/usr/bin:/bin`, the C locale, no system or global configuration, no prompt, no
/// replacement objects). The repository's own configuration is the only one git reads.
fn sealed(repo: &Path) -> Result<std::process::Command> {
    let mut c = cake_core::pinned_tools::git_command()?;
    c.env_clear()
        .envs(cake_core::pinned_tools::git_env(&crate::land_home()?))
        .current_dir(repo);
    Ok(c)
}

/// The user's own signing key (`user.signingkey`), the one setting the signing step takes from
/// outside the repository: read alone, by the sealed git with only `GIT_CONFIG_GLOBAL` lifted
/// (so `<home>/.gitconfig`, `<home>/.config/git/config` and the repository's own configuration
/// are read, the repository's winning, as git itself would pick it), and handed back for
/// `-c user.signingkey=…`. Nothing else in the global configuration is used: the signing call
/// itself runs with `GIT_CONFIG_GLOBAL=/dev/null`. (Not `--global` alone: a clone that names
/// its own key, as cake's tests' serving clones do, must sign with that one, as before.) What
/// the key signs is still held to the pinned key afterwards, so the value can make nothing else
/// pass.
fn signing_key(repo: &Path) -> Result<String> {
    let mut c = sealed(repo)?;
    c.env_remove("GIT_CONFIG_GLOBAL")
        .args(["config", "--get", "user.signingkey"])
        .stdin(Stdio::null());
    let o = c.output().context("run git config --get user.signingkey")?;
    let v = String::from_utf8(o.stdout)
        .context("user.signingkey is not text; nothing was signed")?;
    let v = v.strip_suffix('\n').unwrap_or(&v);
    if !o.status.success() || v.is_empty() {
        bail!("git names no signing key (user.signingkey); nothing was signed");
    }
    if v.chars().any(char::is_control) || v.len() > 4096 {
        bail!("user.signingkey holds a control character or is too long; nothing was signed");
    }
    Ok(v.to_string())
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

/// The commits `tip` adds on `base`, oldest first (parents before children), as git lists them
/// with no replacement objects and no grafts. git's list is then held to the commits' own
/// rehashed bytes: every parent of a listed commit is `base` or another listed commit, so no
/// commit of the branch can be left out of the list (and so out of the check).
fn added(repo: &Path, tip: &str, base: &str) -> Result<Vec<String>> {
    let list: Vec<String> = git(
        repo,
        &[
            "--no-replace-objects",
            "rev-list",
            "--reverse",
            "--topo-order",
            tip,
            &format!("^{base}"),
        ],
        &[("GIT_NO_REPLACE_OBJECTS", "1"), ("GIT_GRAFT_FILE", "/dev/null")],
        None,
    )?
    .lines()
    .map(str::to_string)
    .collect();
    let listed: HashSet<&str> = list.iter().map(String::as_str).collect();
    for c in &list {
        for p in signed_by::parts(repo, c)?.parents {
            if p != base && !listed.contains(p.as_str()) {
                bail!(
                    "{c} stands on {p}, which is neither the base {base} nor a commit of the branch; not pushed"
                );
            }
        }
    }
    Ok(list)
}

/// One commit's parts, from its rehashed bytes (`signed_by::raw`).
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

/// The commit `commit`'s bytes as text, read in-process and rehashed to its id.
fn raw_text(repo: &Path, commit: &str) -> Result<String> {
    String::from_utf8(signed_by::raw(repo, commit)?)
        .with_context(|| format!("{commit}: the commit is not text"))
}

fn parts(repo: &Path, commit: &str) -> Result<Parts> {
    let raw = raw_text(repo, commit)?;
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
/// signing key, ssh by `signed_by::SSH_KEYGEN`): each is made again with its tree, author,
/// committer, dates and message, on the signed copy of its parent, and must come out with that
/// tree and those parents (read from its own bytes). A commit that `check` already verifies, on
/// unchanged parents, is kept. The signed tip; nothing is pushed and no ref moves.
pub fn sign(check: &Verifier, repo: &Path, tip: &str, base: &str) -> Result<String> {
    let mut made: HashMap<String, String> = HashMap::new();
    let mut last = tip.to_string();
    // the format and program are fixed (`git_signing_args`); the key is the user's own, read
    // alone (`signing_key`); the global configuration plays no other part
    let mut signing = crate::approvers::git_signing_args();
    signing.extend(["-c".to_string(), format!("user.signingkey={}", signing_key(repo)?)]);
    // the agent, if any, reaches the signing call alone
    let sock = std::env::var_os("SSH_AUTH_SOCK");
    let sock = sock.as_deref().and_then(|s| s.to_str());
    for c in added(repo, tip, base)? {
        let p = parts(repo, &c)?;
        let parents: Vec<String> = p
            .parents
            .iter()
            .map(|x| made.get(x).cloned().unwrap_or_else(|| x.clone()))
            .collect();
        let signed = if parents == p.parents && check.verify(repo, &c).is_ok() {
            c.clone()
        } else {
            let mut args: Vec<&str> = signing.iter().map(String::as_str).collect();
            args.extend(["commit-tree", "-S", p.tree.as_str()]);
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
            let got = signed_by::parts(repo, &new).with_context(|| format!("sign {c}"))?;
            if got.tree != p.tree || got.parents != parents {
                bail!("signing {c} made {new}, which does not hold its tree on its parents; not signed");
            }
            new
        };
        made.insert(c.clone(), signed.clone());
        last = signed;
    }
    Ok(made.get(tip).cloned().unwrap_or(last))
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
/// commits have unsigned (computed in-process, nothing written).
fn unsigned(repo: &Path, tip: &str, base: &str) -> Result<String> {
    let mut made: HashMap<String, String> = HashMap::new();
    for c in added(repo, tip, base)? {
        let raw = raw_text(repo, &c)?;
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
        made.insert(c, signed_by::commit_id(out.as_bytes())?);
    }
    Ok(made.get(tip).cloned().unwrap_or_else(|| tip.to_string()))
}

/// Refuse unless every commit `tip` adds on `base` verifies by `check`: Bobby's pinned key signed
/// its rehashed bytes.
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
        let ok = std::process::Command::new(signed_by::SSH_KEYGEN)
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
        let signed = sign(&check, &r, &tip, &base).unwrap();
        let g = git(&r, &["log", "-1", "--format=%G?", &signed], &[], None).unwrap();
        assert_eq!(g.trim(), "G", "git's own configuration trusts it");
        let e = require_signed(&check, &r, &signed, &base).unwrap_err().to_string();
        assert!(e.contains("not pushed"), "{e}");
        assert!(!is_signed_copy(&check, &r, &signed, &tip, &base));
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
        // git is told `one` stands on `base`: by a graft, and by a replace ref to a copy of `one`
        // that names `base` as its parent.
        std::fs::create_dir_all(r.join(".git/info")).unwrap();
        std::fs::write(r.join(".git/info/grafts"), format!("{one} {base}\n")).unwrap();
        let raw = String::from_utf8(signed_by::raw(&r, &one).unwrap()).unwrap();
        let copy = raw.replacen(&format!("parent {hidden}"), &format!("parent {base}"), 1);
        let mut c = cake_core::pinned_tools::git_command().unwrap();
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
        g(&["replace", "-f", &one, &copy]);
        let seen = g(&["rev-list", &signed, &format!("^{base}")]);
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
