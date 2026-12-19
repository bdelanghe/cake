//! The lock a live sign holds on the branch it pins. "Once a sign pins a head, nobody pushes to
//! that branch" was a rule in briefs; this makes it a check every push in cake makes before it
//! sends anything (git and gh go through cake, Bobby 2026-12-19).
//!
//! The sign executor writes one record per sign into the pins directory (`CAKE_SIGN_PINS`, else
//! `~/.local/state/chitin/pins`), each `<sign id>.json`:
//!
//! ```json
//! {"v":1, "sign":"3f687855f859", "state":"pending", "repo":"bdelanghe/home",
//!  "branch":"fix/x", "head":"<40 hex>", "pr":2467, "at":"…"}
//! ```
//!
//! or, for a sign that pins several branches, `"pins": [{"repo", "branch", "head", "pr"}, …]` in
//! place of the top-level `repo`, `branch` and `head`. A sign is live while its state is
//! `pending`, `approved` or `running`, and while its state is a word this module does not know
//! (a new state locks until cake learns it). `ran`, `refused` (the executor's final state, an
//! expiry included), `withdrawn`, `expired`, `declined` and `void` lock nothing.
//!
//! A push to a branch a live sign pins is refused, naming the sign and how to go on (withdraw
//! it, or wait for it to run). The one writer allowed is that sign's own lander: a push that names
//! the sign (`cake land --prs … --under-sign <id>`) and leases exactly the head the sign pins, so
//! it replaces the pinned commit and nothing that came after it. A record that cannot be read
//! refuses every push until it is fixed or removed: a lock that cannot be read is not open. No
//! pins directory at all locks nothing (no executor writes one yet).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::Value;

/// Where the pins directory is named, for a test or another chitin state dir.
pub const ENV: &str = "CAKE_SIGN_PINS";

/// Set on the push a sign's own lander sends, for the fleet pre-push hook, which reads the same
/// pins and lets that push through only when it names the pinning sign and replaces its head.
pub const UNDER_ENV: &str = "CAKE_UNDER_SIGN";

/// The states in which a sign locks nothing.
const INERT: [&str; 6] = ["ran", "refused", "withdrawn", "expired", "declined", "void"];

/// One branch one live sign pins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pin {
    pub sign: String,
    pub state: String,
    /// `owner/name`, lowercased
    pub repo: String,
    /// the branch name, without `refs/heads/`
    pub branch: String,
    pub head: String,
}

/// The pins directory: `CAKE_SIGN_PINS`, else `~/.local/state/chitin/pins`; `None` when neither
/// it nor `HOME` is set.
pub fn dir() -> Option<PathBuf> {
    match std::env::var(ENV) {
        Ok(d) if !d.trim().is_empty() => Some(PathBuf::from(d)),
        _ => std::env::var("HOME")
            .ok()
            .filter(|h| !h.is_empty())
            .map(|h| Path::new(&h).join(".local/state/chitin/pins")),
    }
}

/// `owner/name`, lowercased, from `owner/name`, a GitHub URL or an ssh remote.
pub fn repo_key(repo: &str) -> String {
    let r = repo.trim().trim_end_matches('/').trim_end_matches(".git");
    let r = r.rsplit_once("github.com").map_or(r, |(_, rest)| rest);
    r.trim_start_matches([':', '/']).to_ascii_lowercase()
}

fn branch_key(branch: &str) -> &str {
    branch.trim().trim_start_matches("refs/heads/")
}

/// Every branch a live sign pins, read from `dir`. A record that cannot be read is an error that
/// names its file.
pub fn live(dir: &Path) -> Result<Vec<Pin>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => {
            return Err(e).with_context(|| format!("read the sign pins in {}", dir.display()));
        }
    };
    let mut out = vec![];
    let mut files: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    files.sort();
    for f in files {
        out.extend(record(&f).with_context(|| {
            format!(
                "the sign pin {} cannot be read, so no push is sent until it is fixed or removed",
                f.display()
            )
        })?);
    }
    Ok(out)
}

fn record(f: &Path) -> Result<Vec<Pin>> {
    let v: Value = serde_json::from_str(&std::fs::read_to_string(f)?)?;
    let text = |v: &Value, k: &str| -> Result<String> {
        match v[k].as_str().map(str::trim) {
            Some(s) if !s.is_empty() => Ok(s.to_string()),
            _ => bail!("it has no `{k}`"),
        }
    };
    let sign = text(&v, "sign")?;
    let state = text(&v, "state")?.to_ascii_lowercase();
    if INERT.contains(&state.as_str()) {
        return Ok(vec![]);
    }
    let one = |p: &Value| -> Result<Pin> {
        let head = text(p, "head")?;
        if head.len() != 40 || !head.bytes().all(|b| b.is_ascii_hexdigit()) {
            bail!("its head `{head}` is not a full commit id");
        }
        Ok(Pin {
            sign: sign.clone(),
            state: state.clone(),
            repo: repo_key(&text(p, "repo")?),
            branch: branch_key(&text(p, "branch")?).to_string(),
            head: head.to_ascii_lowercase(),
        })
    };
    match v.get("pins") {
        Some(Value::Array(l)) if !l.is_empty() => l.iter().map(one).collect(),
        Some(_) => bail!("its `pins` is not a list of branches"),
        None => Ok(vec![one(&v)?]),
    }
}

/// Refuses `what` (a few words, for the message) moving `branch` of `repo` from `lease` while a
/// live sign pins that branch, unless the push is that sign's own (`under`) and leases exactly
/// the pinned head. Reads the pins in [`dir`].
pub fn refuse(what: &str, repo: &str, branch: &str, lease: &str, under: Option<&str>) -> Result<()> {
    match dir() {
        Some(d) => refuse_in(&d, what, repo, branch, lease, under),
        None => Ok(()),
    }
}

/// [`refuse`], with the pins read from `dir`.
pub fn refuse_in(
    dir: &Path,
    what: &str,
    repo: &str,
    branch: &str,
    lease: &str,
    under: Option<&str>,
) -> Result<()> {
    let (repo, branch) = (repo_key(repo), branch_key(branch));
    let lease = lease.trim().to_ascii_lowercase();
    for p in live(dir)? {
        if p.repo != repo || p.branch != branch {
            continue;
        }
        if under == Some(p.sign.as_str()) {
            if lease == p.head {
                continue;
            }
            bail!(
                "{what}: sign {} pins {repo} {branch} at {}, and this push leases {}: under that sign only the pinned head is replaced; nothing was sent",
                p.sign,
                p.head,
                if lease.is_empty() { "no head" } else { &lease }
            );
        }
        bail!(
            "{what}: {repo} {branch} is pinned by sign {} ({}) at {}, and no push moves a branch a live sign pins. Withdraw the sign, or wait for it to run (its lander is the one writer, with --under-sign {}); nothing was sent",
            p.sign,
            p.state,
            p.head,
            p.sign
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: &str = "0123456789abcdef0123456789abcdef01234567";
    const OTHER: &str = "fedcba9876543210fedcba9876543210fedcba98";

    fn pins(records: &[(&str, &str)]) -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        for (name, body) in records {
            std::fs::write(d.path().join(name), body).unwrap();
        }
        d
    }

    fn one(sign: &str, state: &str) -> String {
        format!(
            r#"{{"v":1,"sign":"{sign}","state":"{state}","repo":"bdelanghe/home","branch":"fix/x","head":"{H}","pr":7}}"#
        )
    }

    #[test]
    fn a_live_sign_locks_its_branch_and_names_how_to_go_on() {
        for state in ["pending", "approved", "running", "someday-new"] {
            let d = pins(&[("s1.json", &one("s1", state))]);
            let e = refuse_in(d.path(), "cake serve", "bdelanghe/home", "fix/x", H, None)
                .unwrap_err()
                .to_string();
            assert!(e.contains("pinned by sign s1"), "{state}: {e}");
            assert!(e.contains("Withdraw the sign, or wait for it to run"), "{e}");
            assert!(e.contains("--under-sign s1"), "{e}");
        }
    }

    #[test]
    fn an_inert_sign_another_branch_or_another_repo_locks_nothing() {
        for state in INERT {
            let d = pins(&[("s1.json", &one("s1", state))]);
            refuse_in(d.path(), "push", "bdelanghe/home", "fix/x", H, None).unwrap();
        }
        let d = pins(&[("s1.json", &one("s1", "pending"))]);
        refuse_in(d.path(), "push", "bdelanghe/home", "fix/y", H, None).unwrap();
        refuse_in(d.path(), "push", "bdelanghe/cake", "fix/x", H, None).unwrap();
        // the repo and the branch are matched however they are written
        for (repo, branch) in [
            ("https://github.com/BDelanghe/home.git", "refs/heads/fix/x"),
            ("git@github.com:bdelanghe/home", "fix/x"),
        ] {
            assert!(refuse_in(d.path(), "push", repo, branch, H, None).is_err(), "{repo}");
        }
    }

    #[test]
    fn the_signs_own_lander_replaces_exactly_the_pinned_head() {
        let d = pins(&[("s1.json", &one("s1", "approved"))]);
        refuse_in(d.path(), "cake land", "bdelanghe/home", "fix/x", H, Some("s1")).unwrap();
        let e = refuse_in(d.path(), "cake land", "bdelanghe/home", "fix/x", OTHER, Some("s1"))
            .unwrap_err()
            .to_string();
        assert!(e.contains("only the pinned head is replaced"), "{e}");
        // naming another sign is no key
        assert!(refuse_in(d.path(), "cake land", "bdelanghe/home", "fix/x", H, Some("s2")).is_err());
    }

    #[test]
    fn a_sign_may_pin_several_branches() {
        let body = format!(
            r#"{{"v":1,"sign":"b1","state":"pending","pins":[{{"repo":"bdelanghe/cake","branch":"a","head":"{H}"}},{{"repo":"bdelanghe/cake","branch":"b","head":"{OTHER}"}}]}}"#
        );
        let d = pins(&[("b1.json", &body)]);
        assert_eq!(live(d.path()).unwrap().len(), 2);
        assert!(refuse_in(d.path(), "push", "bdelanghe/cake", "b", OTHER, None).is_err());
        refuse_in(d.path(), "push", "bdelanghe/cake", "b", OTHER, Some("b1")).unwrap();
    }

    #[test]
    fn an_unreadable_record_refuses_every_push_and_no_directory_refuses_none() {
        for bad in [
            "not json".to_string(),
            r#"{"v":1,"state":"pending","repo":"o/r","branch":"x","head":"0123456789abcdef0123456789abcdef01234567"}"#.to_string(),
            r#"{"v":1,"sign":"s","state":"pending","repo":"o/r","branch":"x","head":"abc"}"#.to_string(),
            r#"{"v":1,"sign":"s","state":"pending","pins":"x"}"#.to_string(),
        ] {
            let d = pins(&[("s.json", &bad)]);
            let e = refuse_in(d.path(), "push", "a/b", "z", H, None).unwrap_err();
            assert!(format!("{e:#}").contains("cannot be read"), "{bad}: {e:#}");
        }
        let d = tempfile::tempdir().unwrap();
        refuse_in(&d.path().join("none"), "push", "a/b", "z", H, None).unwrap();
        // files that are not records are not read
        let d = pins(&[("notes.txt", "anything")]);
        refuse_in(d.path(), "push", "a/b", "z", H, None).unwrap();
    }
}
