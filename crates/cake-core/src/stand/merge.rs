//! `cake stand --merge`: stand a pull request's branch on its stand by merging the stand into it.
//!
//! A rebase (the rest of `cake stand`) writes every commit of the branch again, so a branch of
//! signed commits comes out unsigned. A pull request's branch is stood by a merge instead: one
//! new commit whose parents are the branch's tip and the stand, so every commit of the branch,
//! and its signature, is kept as it is. It is the default for any branch that is not `wip/*`.
//!
//! The merge is the one GitHub will see. GitHub merges with no merge driver from
//! `.gitattributes`, so a file declared `merge=union` there still conflicts on GitHub (and a
//! conflicting pull request runs no `pull_request` workflow). This merges the same way
//! ([`super::github_merge`]) and then resolves, by keeping both sides' records
//! ([`keep_both`]), only the conflicted files that BOTH sides declare `merge=union`. Any other
//! conflict is refused: it is a person's to resolve, and so is a resolution that would keep a
//! conflict marker line. The tree is checked to differ from GitHub's merge only in the resolved
//! files. (The stand is the commit's second parent, so GitHub's merge of the two is the commit's
//! own tree.) A branch whose remote copy has commits the local one lacks is refused too.
//!
//! The merge commit is cake's and is not signed (cake signs nothing as anyone). Nothing is
//! deleted and nothing is sent: `--apply` moves only the local branch, and only from the tip
//! this read (a checked-out branch fast-forwards in its worktree). The old tip is the merge's
//! first parent, so the new tip is a fast-forward of the old one.

use std::collections::HashSet;
use std::path::Path;

use anyhow::{Result, bail};
use serde::Serialize;

use super::{Opts, github_merge, is_ancestor, mode_at, rev_opt, run, run_env, worktrees};

#[derive(Debug, Clone, Serialize)]
pub struct Merged {
    pub repo: String,
    pub branch: String,
    /// the branch's tip as read
    pub tip: String,
    pub stand: String,
    pub stand_tip: String,
    /// "already on the stand" | "merge" | "refused"
    pub state: String,
    /// the commits of the branch past the stand, kept as they are (with their signatures)
    pub kept: usize,
    /// the files GitHub's merge of the tip and the stand conflicts on
    pub github_conflicts: Vec<String>,
    /// of those, the ones both sides declare `merge=union`, resolved by keeping both sides
    pub resolved: Vec<String>,
    /// the merge's tree and commit (written as objects; no ref points at them before --apply)
    pub tree: Option<String>,
    pub commit: Option<String>,
    pub refusals: Vec<String>,
    /// with --apply: the branch moved to `commit`
    pub applied: bool,
}

fn git(repo: &Path, args: &[&str]) -> Result<String> {
    super::git(repo, args).map(|s| s.trim().to_string())
}

/// The lines of a text, without their newlines (a last line without one counts too).
fn lines_of(b: &[u8]) -> Vec<&[u8]> {
    let mut v: Vec<&[u8]> = b.split(|c| *c == b'\n').collect();
    if v.last().is_some_and(|l| l.is_empty()) {
        v.pop();
    }
    v
}

/// A union merge that keeps both sides' records, in a stable order: the stand's (`theirs`) lines,
/// less the ones the branch (`ours`) deleted since `base`, then the lines the branch added that
/// the stand does not have, in the branch's order. A line deleted on either side stays deleted.
pub fn keep_both(base: &[u8], ours: &[u8], theirs: &[u8]) -> Vec<u8> {
    let (b, o, t) = (lines_of(base), lines_of(ours), lines_of(theirs));
    let sb: HashSet<&[u8]> = b.iter().copied().collect();
    let so: HashSet<&[u8]> = o.iter().copied().collect();
    let st: HashSet<&[u8]> = t.iter().copied().collect();
    let mut out: Vec<u8> = vec![];
    let kept = t.iter().filter(|l| !(sb.contains(*l) && !so.contains(*l)));
    let added = o.iter().filter(|l| !st.contains(*l) && !sb.contains(*l));
    for l in kept.chain(added) {
        out.extend_from_slice(l);
        out.push(b'\n');
    }
    out
}

/// Whether a text has a line that opens or closes a conflict.
fn has_marker_line(b: &[u8]) -> bool {
    lines_of(b)
        .iter()
        .any(|l| l.starts_with(b"<<<<<<< ") || l.starts_with(b">>>>>>> ") || *l == b"=======")
}

/// Whether `path` is declared `merge=union` in `tree_ish`'s own `.gitattributes`.
fn union_at(repo: &Path, tree_ish: &str, path: &str) -> bool {
    let src = format!("--source={tree_ish}");
    run(repo, &["check-attr", &src, "merge", "--", path])
        .map(|o| o.ok && o.out.trim_end().ends_with(": merge: union"))
        .unwrap_or(false)
}

/// The blob of `path` in `tree_ish` when it is a regular file there.
fn blob_at(repo: &Path, tree_ish: &str, path: &str) -> Option<(String, Vec<u8>)> {
    let mode = mode_at(repo, tree_ish, path)?;
    if mode != "100644" && mode != "100755" {
        return None;
    }
    let o = run(repo, &["cat-file", "blob", &format!("{tree_ish}:{path}")]).ok()?;
    o.ok.then(|| (mode, o.raw))
}

/// What [`plan`] makes of a merge stand.
#[derive(Debug, Clone, Default)]
pub struct Plan {
    /// the stand is already in `tip`: there is nothing to merge, and no tree
    pub already: bool,
    pub github_conflicts: Vec<String>,
    pub resolved: Vec<String>,
    /// the merge's tree, when there are no refusals and something to merge
    pub tree: Option<String>,
    pub refusals: Vec<String>,
}

/// What a merge stand of the commit `tip` on the commit `stand_tip` makes: the tree, or why there
/// is none. Pure in the commits: it reads no ref and no remote, only the object store, so the same
/// two commits plan the same tree wherever and whenever it runs (`cake signed-serve` recomputes a
/// stood branch's tree with it from the merge commit's two parents). `branch` and `stand` only
/// name the sides in a refusal; `now` only names a temporary index file.
pub fn plan(
    repo: &Path,
    tip: &str,
    stand_tip: &str,
    branch: &str,
    stand: &str,
    now: u64,
) -> Result<Plan> {
    let mut p = Plan::default();
    if is_ancestor(repo, stand_tip, tip) {
        p.already = true;
        return Ok(p);
    }
    // no common history: merge-base exits 1 and prints nothing
    let mb = run(repo, &["merge-base", "--all", tip, stand_tip])?;
    let bases: Vec<&str> = if mb.ok { mb.out.lines().collect() } else { vec![] };
    if bases.len() != 1 {
        p.refusals.push(format!(
            "{branch} and {stand} have {} merge bases, not one: a person merges this one",
            bases.len()
        ));
        return Ok(p);
    }
    let base = bases[0].to_string();
    let (gh_tree, conflicts) = github_merge(repo, tip, stand_tip)?;
    p.github_conflicts = conflicts.clone();
    let mut fixes: Vec<(String, String, String)> = vec![]; // path, mode, blob
    for f in &conflicts {
        if !(union_at(repo, tip, f) && union_at(repo, stand_tip, f)) {
            p.refusals.push(format!(
                "GitHub will call {f} conflicting, and it is not declared merge=union on both sides: a person resolves it"
            ));
            continue;
        }
        let (Some((_, b)), Some((mode, ours)), Some((_, theirs))) = (
            blob_at(repo, &base, f),
            blob_at(repo, tip, f),
            blob_at(repo, stand_tip, f),
        ) else {
            p.refusals.push(format!(
                "{f} is declared merge=union but is not a file on all three sides (base, {branch}, {stand}): a person resolves it"
            ));
            continue;
        };
        let text = keep_both(&b, &ours, &theirs);
        if has_marker_line(&text) {
            p.refusals.push(format!(
                "{f} would keep a conflict marker line (<<<<<<< or >>>>>>>) from one side: a person resolves it"
            ));
            continue;
        }
        let o = run_env(repo, &["hash-object", "-w", "--stdin"], &[], Some(&text))?;
        if !o.ok {
            bail!("git hash-object: {}", o.err.trim());
        }
        fixes.push((f.clone(), mode, o.out.trim().to_string()));
    }
    if !p.refusals.is_empty() {
        return Ok(p);
    }
    let tree = if fixes.is_empty() {
        gh_tree.clone()
    } else {
        let index = std::env::temp_dir().join(format!(
            "cake-stand-merge-{}-{}.index",
            std::process::id(),
            now
        ));
        let ix = index.to_string_lossy().to_string();
        let env = [("GIT_INDEX_FILE", ix.as_str())];
        let step = |args: &[&str]| -> Result<String> {
            let r = run_env(repo, args, &env, None)?;
            if !r.ok {
                bail!("git {}: {}", args.join(" "), r.err.trim());
            }
            Ok(r.out.trim().to_string())
        };
        let made = (|| {
            step(&["read-tree", &gh_tree])?;
            for (path, mode, blob) in &fixes {
                step(&["update-index", "--cacheinfo", &format!("{mode},{blob},{path}")])?;
            }
            step(&["write-tree"])
        })();
        let _ = std::fs::remove_file(&index);
        made?
    };
    // only the resolved files differ from GitHub's merge
    let differ = super::nul(&git(repo, &["diff", "--name-only", "-z", &gh_tree, &tree])?);
    let mut want: Vec<String> = fixes.iter().map(|f| f.0.clone()).collect();
    want.sort();
    let mut got = differ.clone();
    got.sort();
    if got != want {
        bail!(
            "the resolved tree differs from GitHub's merge in {got:?}, not only in the resolved {want:?}: nothing was written to a branch"
        );
    }
    p.resolved = want;
    p.tree = Some(tree);
    Ok(p)
}

/// The branch and the plan, read; nothing moves.
pub fn report(o: &Opts) -> Result<Merged> {
    let repo = o.repo.as_path();
    let branch = super::branch_named(repo, o.wip.as_deref())?;
    let Some(tip) = rev_opt(repo, &format!("refs/heads/{branch}")) else {
        bail!("there is no local branch {branch}");
    };
    let (stand, stand_tip) = super::resolve_stand(o, &branch)?;
    let mut m = Merged {
        repo: repo.display().to_string(),
        branch: branch.clone(),
        tip: tip.clone(),
        stand: stand.clone(),
        stand_tip: stand_tip.clone(),
        state: "merge".into(),
        kept: 0,
        github_conflicts: vec![],
        resolved: vec![],
        tree: None,
        commit: None,
        refusals: vec![],
        applied: false,
    };
    let short_stand = stand.strip_prefix(&format!("{}/", o.remote)).unwrap_or(&stand);
    if branch == short_stand || ["main", "master", "trunk"].contains(&branch.as_str()) {
        m.refusals.push(format!(
            "{branch} is a trunk: cake stands a branch on a trunk, never the trunk itself"
        ));
        m.state = "refused".into();
        return Ok(m);
    }
    m.kept = git(repo, &["rev-list", "--count", &format!("{stand_tip}..{tip}")])?
        .parse()
        .unwrap_or(0);
    // a merge on a stale local tip would be refused when sent: say so now
    if let Some(r) = rev_opt(repo, &format!("refs/remotes/{}/{branch}", o.remote))
        && !is_ancestor(repo, &r, &tip)
    {
        m.refusals.push(format!(
            "{}/{branch} ({}) has commits the local {branch} does not: bring them in first (git merge --ff-only {}/{branch})",
            o.remote,
            super::short(&r),
            o.remote
        ));
        m.state = "refused".into();
        return Ok(m);
    }
    let p = plan(repo, &tip, &stand_tip, &branch, &stand, o.now)?;
    m.github_conflicts = p.github_conflicts;
    m.resolved = p.resolved;
    if p.already {
        m.state = "already on the stand".into();
        return Ok(m);
    }
    if !p.refusals.is_empty() {
        m.refusals = p.refusals;
        m.state = "refused".into();
        return Ok(m);
    }
    let Some(tree) = p.tree else {
        bail!("the merge of {branch} and {stand} made no tree: nothing was written to a branch");
    };
    let mut msg = format!("Merge {stand} into {branch}\n");
    if !m.resolved.is_empty() {
        msg.push_str(&format!(
            "\nGitHub merges with no merge driver, so these conflicted there; cake stand kept both sides' records (merge=union on both sides):\n{}\n",
            m.resolved
                .iter()
                .map(|f| format!("- {f}"))
                .collect::<Vec<_>>()
                .join("\n")
        ));
    }
    let date = format!("@{} +0000", o.now);
    // the sealed git reads no global config: the account's own name and email ride as -c
    let who = crate::pinned_tools::account_identity_args(repo)?;
    let who: Vec<&str> = who.iter().map(String::as_str).collect();
    let c = run_env(
        repo,
        &[
            who.as_slice(),
            &[
                "commit-tree",
                "--no-gpg-sign",
                &tree,
                "-p",
                &tip,
                "-p",
                &stand_tip,
                "-F",
                "-",
            ][..],
        ]
        .concat(),
        &[
            ("GIT_AUTHOR_DATE", date.as_str()),
            ("GIT_COMMITTER_DATE", date.as_str()),
        ],
        Some(msg.as_bytes()),
    )?;
    if !c.ok {
        bail!("git commit-tree: {}", c.err.trim());
    }
    let commit = c.out.trim().to_string();
    m.tree = Some(tree);
    m.commit = Some(commit);
    Ok(m)
}

/// Move the branch to the merge `m` planned, only from the tip `m` read. A branch checked out in
/// a worktree fast-forwards there (`git merge --ff-only`), so its files follow; one checked out
/// nowhere moves by `update-ref` with the old tip as the expected value.
pub fn apply(o: &Opts, m: &mut Merged) -> Result<()> {
    if !m.refusals.is_empty() {
        bail!("refused (see above): {} was not moved", m.branch);
    }
    let Some(commit) = m.commit.clone() else {
        return Ok(());
    };
    let repo = o.repo.as_path();
    let wts: Vec<_> = worktrees(repo)?.into_iter().filter(|w| !w.prunable).collect();
    let full = format!("refs/heads/{}", m.branch);
    if let Some(w) = wts
        .iter()
        .find(|w| super::rebasing_branch(&w.path).as_deref() == Some(full.as_str()))
    {
        bail!(
            "{} is in the middle of a rebase of {}: finish or abort it first; nothing was moved",
            w.path,
            m.branch
        );
    }
    let held: Vec<_> = wts
        .iter()
        .filter(|w| w.branch.as_deref() == Some(m.branch.as_str()))
        .collect();
    if held.len() > 1 {
        bail!(
            "{} is checked out in {} worktrees: one would be left behind; nothing was moved",
            m.branch,
            held.len()
        );
    }
    match held.first() {
        Some(w) => {
            let wt = Path::new(&w.path);
            let now = git(wt, &["rev-parse", "HEAD"])?;
            if now != m.tip {
                bail!(
                    "{} moved to {now} since it was read at {}: run cake stand again; nothing was moved",
                    m.branch,
                    m.tip
                );
            }
            // never over an ignored file the stand starts to track
            git(
                wt,
                &["merge", "--ff-only", "--no-edit", "--no-overwrite-ignore", &commit],
            )?;
            let after = git(wt, &["rev-parse", "HEAD"])?;
            if after != commit {
                bail!(
                    "{} is at {after} after the fast-forward, not the merge commit {commit}: something else moved it",
                    m.branch
                );
            }
        }
        None => {
            git(
                repo,
                &[
                    "update-ref",
                    "-m",
                    "cake stand --merge",
                    &format!("refs/heads/{}", m.branch),
                    &commit,
                    &m.tip,
                ],
            )?;
        }
    }
    m.applied = true;
    Ok(())
}

impl Merged {
    pub fn text(&self) -> String {
        let mut s = format!(
            "{} at {} on {} at {}\n",
            self.branch,
            super::short(&self.tip),
            self.stand,
            super::short(&self.stand_tip)
        );
        match self.state.as_str() {
            "already on the stand" => {
                s.push_str("already on the stand: nothing to merge\n");
                return s;
            }
            "refused" => {
                for r in &self.refusals {
                    s.push_str(&format!("refused: {r}\n"));
                }
                return s;
            }
            _ => {}
        }
        s.push_str(&format!(
            "merge: {} commit(s) of {} kept as they are, signatures and all; one merge commit on top\n",
            self.kept, self.branch
        ));
        if !self.resolved.is_empty() {
            s.push_str(&format!(
                "GitHub would call it conflicting in {}; resolved by keeping both sides' records (merge=union on both sides)\n",
                self.resolved.join(", ")
            ));
        }
        if let (Some(t), Some(c)) = (&self.tree, &self.commit) {
            s.push_str(&format!("tree {t}\ncommit {c}\n"));
        }
        if self.applied {
            s.push_str(&format!("{} moved to the merge commit\n", self.branch));
        } else {
            s.push_str("dry run: run again with --apply to move the branch\n");
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::keep_both;

    #[test]
    fn keep_both_keeps_the_stand_then_the_branch_additions() {
        let base = b"a\nb\n";
        let ours = b"a\nb\nmine\n";
        let theirs = b"a\nb\nyours\n";
        assert_eq!(keep_both(base, ours, theirs), b"a\nb\nyours\nmine\n");
    }

    #[test]
    fn keep_both_keeps_a_deletion_from_either_side() {
        let base = b"a\nb\nc\n";
        let ours = b"a\nc\nmine\n"; // b deleted on the branch
        let theirs = b"b\nc\n"; // a deleted on the stand
        assert_eq!(keep_both(base, ours, theirs), b"c\nmine\n");
    }

    #[test]
    fn keep_both_moves_a_record_both_had_only_once() {
        // the branch added r, and the stand added it too: one copy, where the stand has it
        assert_eq!(keep_both(b"a\n", b"a\nr\n", b"a\nr\ns\n"), b"a\nr\ns\n");
    }
}
