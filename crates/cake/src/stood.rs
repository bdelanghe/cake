//! Whether a commit is the merge stand `cake stand --merge` makes of a pull request's branch: the
//! one check both pushes of a stood branch make before anything is sent, `cake stand --push` of a
//! branch that is not a wip (wip_push.rs) and signed-serve's stand order (signed.rs,
//! `carry_out_stand`). It reads; it sends nothing.

use std::path::Path;

use anyhow::{Result, bail};

/// The pinned git in `repo`, sealed (`cake_core::pinned_tools::sealed_git`): none of the caller's
/// environment, no system or global configuration, no replacement objects.
fn git(repo: &Path, args: &[&str]) -> Result<String> {
    // the repository's own configuration checked first, `git_guard::args` over it
    let o = cake_core::git_guard::checked_git(repo, &crate::cli::account_home()?)?
        .args(args)
        .output()?;
    if !o.status.success() {
        bail!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&o.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
}

/// What `remote` holds for its default branch `default` right now, asked of the remote itself
/// instead of using the clone's last fetch. An unreadable remote or missing branch is an error.
fn trunk_tip(
    refs: &crate::remote_refs::RemoteRefs<'_, impl Fn(&[&str]) -> Result<String>>,
    default: &str,
) -> Result<String> {
    let remote = refs.remote;
    match refs.branch(default)? {
        Some(tip) => Ok(tip),
        None => bail!(
            "{remote} holds no {default}, its default branch, so what the stand brings in cannot be checked against the trunk; nothing was sent"
        ),
    }
}

/// Refuses unless `new` is exactly the merge stand of `old` on the trunk, in `repo`'s object
/// store, with `remote` and its default branch `default` (as GitHub names it, read by the caller):
/// 1. `new` is a merge commit of exactly two parents, the first `old` (the lease);
/// 2. its second parent is an ancestor of `remote`'s `default` tip, read from the remote now,
///    so what the merge brings in is already on the trunk and nothing else;
/// 3. `cake stand --merge`'s plan of `old` on that second parent
///    ([`cake_core::stand::merge::plan`], from the two commits alone) makes, with no refusal,
///    exactly `new`'s tree.
///
/// `branch` only names the branch in a refusal. An `Err` is a refusal, and nothing was sent.
pub fn check_merge_stand(
    repo: &Path,
    refs: &crate::remote_refs::RemoteRefs<'_, impl Fn(&[&str]) -> Result<String>>,
    default: &str,
    branch: &str,
    old: &str,
    new: &str,
) -> Result<()> {
    let remote = refs.remote;
    // 1. a merge commit whose first parent is old
    let parents: Vec<String> = git(repo, &["rev-list", "--parents", "-n", "1", new])?
        .split_whitespace()
        .skip(1)
        .map(String::from)
        .collect();
    let [first, second] = parents.as_slice() else {
        bail!(
            "{new} has {} parent(s), and a stood branch's tip is one merge commit of two: nothing was sent",
            parents.len()
        );
    };
    if first != old {
        bail!("{new}'s first parent is {first}, not {old}, what {remote} holds for {branch}; nothing was sent");
    }
    // 2. the second parent is the trunk's, as the remote holds it now
    let tip = trunk_tip(refs, default)?;
    if git(repo, &["cat-file", "-e", &format!("{tip}^{{commit}}")]).is_err() {
        bail!(
            "{remote}'s {default} is at {tip}, which is not in {}: fetch {remote} there first, so the merge's second parent can be checked against the trunk; nothing was sent",
            repo.display()
        );
    }
    if !cake_core::tree::is_ancestor(repo, second, &tip) {
        bail!(
            "{new}'s second parent {second} is not in {remote}'s {default} ({tip}): a stand merges in only the trunk; nothing was sent"
        );
    }
    // 3. the merge stand of old on the second parent makes exactly new's tree
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let planned = cake_core::stand::merge::plan(repo, old, second, branch, second, secs)?;
    if planned.already {
        bail!("{second} is already in {old}: there is nothing for a merge stand to bring in; nothing was sent");
    }
    if !planned.refusals.is_empty() {
        bail!(
            "cake stand --merge refuses {old} on {second}: {}; nothing was sent",
            planned.refusals.join("; ")
        );
    }
    let tree = git(repo, &["rev-parse", &format!("{new}^{{tree}}")])?;
    if planned.tree.as_deref() != Some(tree.as_str()) {
        bail!(
            "{new}'s tree is {tree}, and cake stand --merge of {old} on {second} makes {}: the commit is not that stand; nothing was sent",
            planned.tree.as_deref().unwrap_or("no tree")
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::trunk_tip;
    use crate::remote_refs::{
        RemoteRefs,
        tests::{Fixture, REPO},
    };

    #[test]
    fn stood_trunk_tip_uses_rest() {
        let test = Fixture::new(|fake, sha| {
            fake.set_ref(REPO, "refs/heads/branch/with#hash", sha);
        });
        // The fixture sets `core.sshCommand` so no transport can run, which cake's own checked git
        // refuses; the remote's url is read by the test's git, and every ref comes over REST.
        let refs = RemoteRefs::new("origin", &test.github, |args| Ok(test.git(args)));
        assert_eq!(trunk_tip(&refs, "branch/with#hash").unwrap(), test.sha);
        let missing = trunk_tip(&refs, "missing").unwrap_err();
        assert!(
            missing
                .to_string()
                .starts_with("origin holds no missing, its default branch")
        );
    }
}
