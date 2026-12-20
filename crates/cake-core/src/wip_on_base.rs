//! A wip is one commit on its base (bobby, 2026-12-15: "make sure that wip is only one commit").
//!
//! The one rule, in one place, behind:
//! - `cake stand --all` and `cake watch` (`stand = true`): a wip that is not one commit on its
//!   stand is flattened onto it, even when the stand has not moved;
//! - signed-serve: a pinned wip that is not one commit on the plan's base is not served;
//! - `cake wip-on-base`: the same check for a caller outside cake, such as the cut flake's
//!   `checks.wip-on-base`;
//! - home's Empathic pre-push hook, which refuses the push of such a wip (the hook is shell: it
//!   says the same thing, and points at the same fix).
//!
//! The fix is always `cake stand --flatten`: the stand plus one commit with the wip's tree.

use std::path::Path;

use anyhow::{Result, bail};

/// How the wip's one parent must stand to the base.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Base {
    /// the parent is the base itself (a pinned base: the cut flake)
    Exactly,
    /// the parent is the base or a commit the base contains (main moved on since the wip was
    /// stood: still one commit on main, and `cake watch` stands it again)
    OnOrBelow,
}

fn git(repo: &Path, args: &[&str]) -> Option<String> {
    let o = crate::pinned_tools::account_git()
        .ok()?
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .ok()?;
    o.status
        .success()
        .then(|| String::from_utf8_lossy(&o.stdout).trim().to_string())
}

fn commit(repo: &Path, what: &str, r: &str) -> Result<String> {
    match git(repo, &["rev-parse", "--verify", "-q", &format!("{r}^{{commit}}")]) {
        Some(c) if !c.is_empty() => Ok(c),
        _ => bail!("the {what} {r} is not a commit in {}", repo.display()),
    }
}

/// `Ok(parent)` when `wip` is exactly one commit whose single parent is `base` (or, with
/// [`Base::OnOrBelow`], a commit `base` contains). Otherwise an error naming the wip's commit, the
/// base's commit, what is wrong, and the fix.
pub fn check(repo: &Path, wip: &str, base: &str, how: Base) -> Result<String> {
    let w = commit(repo, "wip", wip)?;
    let b = commit(repo, "base", base)?;
    let line = git(repo, &["rev-list", "--parents", "-n", "1", &w]).unwrap_or_default();
    let parents: Vec<&str> = line.split_whitespace().skip(1).collect();
    let fix = "flatten it with `cake stand --flatten` (the base plus one commit with the wip's tree)";
    let &[p] = parents.as_slice() else {
        bail!(
            "the wip {w} is not one commit on the base {b}: it has {} parents ({}); {fix}",
            parents.len(),
            parents.join(", ")
        );
    };
    let on = match how {
        Base::Exactly => p == b,
        Base::OnOrBelow => git(repo, &["merge-base", "--is-ancestor", p, &b]).is_some(),
    };
    if !on {
        let count = git(repo, &["rev-list", "--count", &format!("{b}..{w}")]).unwrap_or_default();
        let wanted = match how {
            Base::Exactly => "the base itself",
            Base::OnOrBelow => "on the base",
        };
        bail!(
            "the wip {w} is not one commit on the base {b}: its parent {p} is not {wanted} ({count} commits are on the wip and not on the base); {fix}"
        );
    }
    Ok(p.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn g(d: &Path, a: &[&str]) -> String {
        let o = std::process::Command::new("git").arg("-C").arg(d).args(a).output().unwrap();
        assert!(o.status.success(), "{a:?}: {}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    }

    fn on(d: &Path, parents: &[&String], msg: &str) -> String {
        let tree = g(d, &["rev-parse", "HEAD^{tree}"]);
        let mut a = vec!["-c", "user.name=t", "-c", "user.email=t@t", "commit-tree", tree.as_str(), "-m", msg];
        for p in parents {
            a.extend(["-p", p.as_str()]);
        }
        g(d, &a)
    }

    fn repo() -> (tempfile::TempDir, String) {
        let t = tempfile::tempdir().unwrap();
        let d = t.path();
        g(d, &["init", "-q", "-b", "main"]);
        g(d, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "base"]);
        let base = g(d, &["rev-parse", "HEAD"]);
        (t, base)
    }

    #[test]
    fn one_commit_on_the_base_passes_both_ways() {
        let (t, base) = repo();
        let wip = on(t.path(), &[&base], "wip");
        assert_eq!(check(t.path(), &wip, &base, Base::Exactly).unwrap(), base);
        assert_eq!(check(t.path(), &wip, &base, Base::OnOrBelow).unwrap(), base);
    }

    #[test]
    fn one_commit_on_an_older_base_passes_only_on_or_below() {
        let (t, base) = repo();
        let wip = on(t.path(), &[&base], "wip");
        let moved = on(t.path(), &[&base], "main moved");
        assert!(check(t.path(), &wip, &moved, Base::OnOrBelow).is_ok());
        let e = check(t.path(), &wip, &moved, Base::Exactly).unwrap_err().to_string();
        assert!(e.contains(&wip) && e.contains(&moved) && e.contains("cake stand --flatten"), "{e}");
    }

    #[test]
    fn two_commits_a_side_parent_and_a_merge_are_refused_naming_both_shas() {
        let (t, base) = repo();
        let one = on(t.path(), &[&base], "one");
        let two = on(t.path(), &[&one], "two");
        let side = on(t.path(), &[&base], "side");
        let merge = on(t.path(), &[&one, &side], "merge");
        let root = on(t.path(), &[], "a root");
        for (wip, why) in [(&two, "2 commits"), (&merge, "2 parents"), (&root, "0 parents")] {
            for how in [Base::Exactly, Base::OnOrBelow] {
                let e = check(t.path(), wip, &base, how).unwrap_err().to_string();
                assert!(e.contains(wip.as_str()) && e.contains(&base), "{e}");
                assert!(e.contains(why), "{why}: {e}");
                assert!(e.contains("cake stand --flatten"), "{e}");
            }
        }
        // one commit, but on a commit main never had
        let off = on(t.path(), &[&side], "off");
        let e = check(t.path(), &off, &one, Base::OnOrBelow).unwrap_err().to_string();
        assert!(e.contains(&side) && e.contains(&off) && e.contains(&one), "{e}");
    }

    #[test]
    fn a_name_that_is_not_a_commit_is_refused() {
        let (t, base) = repo();
        let e = check(t.path(), "no-such", &base, Base::Exactly).unwrap_err().to_string();
        assert!(e.contains("the wip no-such is not a commit"), "{e}");
    }
}
