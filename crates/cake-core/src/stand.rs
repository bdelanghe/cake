//! `cake stand`: move the wip onto a newer stand (the branch the cake sits on), with proof.
//!
//! cake's other verbs never rewrite the wip (`sync` waits until the author has rebased it). This
//! is the one verb that does the rebase, and it is deliberately separate: it is run by hand, never
//! by `watch` or `sync`, and it only ever moves the local wip branch. Its rules:
//! - A stale local copy is PROVEN stale, never assumed: every commit that is on the local wip but
//!   not on the remote wip is classified by `git patch-id` (patch-equal to a commit on the remote
//!   wip or on the stand), by same subject and same touched paths (similar, not proof), or
//!   unmatched (it exists nowhere remote).
//! - The rebase happens in a temporary detached worktree. The checkout is not touched by a dry
//!   run, and `--apply` moves the branch only after the result is verified.
//! - The wip stays a series of commits (a rebase, not a squash). `cake bake` and `cake ice` read
//!   the wip's tree, so they are unaffected by the new commit ids; the plan is re-iced afterwards.
//! - Nothing is pushed and nothing is deleted: the old tip is kept on `backup/wip-<UTC>`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow, bail};
use cake_git::{
    ChangeKind, CommitId, Expect, Merges, ObjectId, Order, Range, Replay, TreeEdit, Vcs, Walk,
    Worktree,
};
use serde::Serialize;

pub struct Opts<'a> {
    /// the repository, as cake's version-control interface
    pub vcs: &'a dyn Vcs,
    /// where it is on disk (the plan file is read from here; messages name it)
    pub repo: PathBuf,
    /// the wip branch; `None` = the branch the checkout is on
    pub wip: Option<String>,
    /// the stand; `None` = the plan's `[meta] base` at the remote, else the remote's default branch
    pub onto: Option<String>,
    pub remote: String,
    /// where the plan is looked for (a file under the repo, else a blob of the wip)
    pub plan: String,
    pub apply: bool,
    /// `--flatten`: the new wip is the stand plus ONE commit, the three-way merge of the wip and the stand
    pub flatten: bool,
    /// `--from local|remote`: which wip is the source of a flatten (default: by the rule in the docs)
    pub from: Option<String>,
    /// `--resolve REF`: a side ref a person or agent has resolved; verify it and move the wip
    pub resolve: Option<String>,
    /// `--restack` (with `--resolve`): the stand moved under a side ref that holds decisions; recompute the merge on it and carry the decisions whose blobs did not change
    pub restack: bool,
    /// unix seconds (names the backup branch)
    pub now: u64,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Pair {
    pub ahead: usize,
    pub behind: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct Counterpart {
    pub commit: String,
    /// "remote-wip" or "stand"
    pub on: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Proof {
    pub commit: String,
    pub subject: String,
    /// "patch-equal" | "same-subject-paths" | "unmatched"
    pub class: String,
    pub counterpart: Option<Counterpart>,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Dirty {
    pub worktree: String,
    pub tracked: usize,
    pub untracked: usize,
    pub files: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Stray {
    /// "branch" or "worktree"
    pub kind: String,
    pub name: String,
    pub tip: String,
    /// commits reachable from this tip and from no remote ref
    pub commits: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct Dropped {
    pub commit: String,
    pub subject: String,
    /// the commit on the stand with the same patch
    pub on_stand: Option<String>,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Conflict {
    /// "rebase" (replaying `commit`) or "merge" (the three-way merge of old wip and stand)
    pub kind: String,
    pub commit: Option<String>,
    pub files: Vec<String>,
    /// for a merge conflict: each file with the blob on each side
    pub sides: Vec<Side>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct Side {
    pub path: String,
    /// "content", "binary", "symlink", "gitlink", "modify/delete", "add/add", or "wip-vs-wip" (the local and remote wips disagree; then `wip` is the local blob and `stand` the remote one)
    pub kind: String,
    /// `--from`, as the tie-break label for a wip-vs-wip decision (nothing is chosen for you)
    pub preferred: Option<String>,
    /// the blob at the merge base (none if the file is new on both sides)
    pub base: Option<String>,
    /// the blob on the wip being moved
    pub wip: Option<String>,
    /// the blob on the stand
    pub stand: Option<String>,
    /// wip-vs-wip only: the blob on the remote wip (`wip` is the local one)
    pub remote: Option<String>,
    /// file modes (100644, 100755, 120000, 160000) of the wip, stand and remote blobs: a claim must match them
    pub wip_mode: Option<String>,
    pub stand_mode: Option<String>,
    pub remote_mode: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Restack {
    /// `path = claim`, replayed because the three blobs are unchanged
    pub carried: Vec<String>,
    /// paths that still need a decision (new conflicts, or blobs that changed)
    pub undecided: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Flat {
    /// commits of the old wip folded into the one (not on the stand)
    pub folded: usize,
    /// their subjects, newest first, at most 40
    pub subjects: Vec<String>,
    /// the new wip commit (clean), or the commit holding the conflicted tree (side ref)
    pub commit: Option<String>,
    /// the local and remote wip tips that were merged first when they had diverged
    pub merged_wips: Option<(String, String)>,
    /// 1: the two wips disagree and that is decided first (the side ref holds only their merge); 2: the merge with the stand
    pub stage: u8,
    /// the side ref a conflicted result is written to (one per wip)
    pub side: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Rebase {
    /// nothing to do: the local wip already has the stand and everything the remote wip has
    pub noop: bool,
    /// "local" (carries every local commit) or "remote" (the local copy is replaced)
    pub source: String,
    pub source_tip: String,
    pub replay: Vec<String>,
    pub dropped: Vec<Dropped>,
    pub merges_flattened: usize,
    pub predicted_tip: Option<String>,
    pub predicted_commits: Option<usize>,
    pub predicted_tree: Option<String>,
    /// the tree `git merge-tree` gives for old wip + stand
    pub merge_tree: Option<String>,
    pub tree_matches: Option<bool>,
    pub conflicts: Vec<Conflict>,
    /// paths where the old LOCAL tip has content the result lacks (checked when the remote wip is the source)
    pub local_content_missing: Vec<String>,
    /// paths where the remote wip has content the result lacks (checked when the local wip is the source of a flatten)
    pub remote_content_missing: Vec<String>,
    pub flatten: Option<Flat>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Applied {
    pub backup: String,
    /// the fetched remote wip tip, kept too when it differs from the local one (the push overwrites it)
    pub backup_remote: Option<String>,
    pub old_tip: String,
    pub new_tip: String,
    pub tree: String,
    pub checkout: String,
    pub not_done: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub repo: String,
    pub wip: String,
    pub remote: String,
    pub stand: String,
    pub stand_tip: String,
    pub remote_tip: Option<String>,
    pub local_tip: Option<String>,
    pub remote_vs_stand: Option<Pair>,
    pub local_vs_stand: Option<Pair>,
    pub local_vs_remote: Option<Pair>,
    pub proof: Vec<Proof>,
    /// every local-only commit is patch-equal to a remote one (or there are none)
    pub proven: bool,
    pub uncommitted: Vec<Dirty>,
    pub unpushed_elsewhere: Vec<Stray>,
    pub rebase: Rebase,
    /// why `--apply` would refuse
    pub refusals: Vec<String>,
    /// the dry run's exit: nothing needs a human
    pub clean: bool,
    pub applied: Option<Applied>,
    /// "dry-run" or "apply"
    pub mode: String,
    /// set when `--apply` failed after the report; the backup, if any, is named in it
    pub error: Option<String>,
    /// where a conflicted flatten was written (the wip is untouched)
    pub side_ref: Option<String>,
    /// the live side ref of this wip, if one exists
    pub live_side_ref: Option<String>,
    /// after `--restack`: which decisions were carried and which are new
    pub restacked: Option<Restack>,
}

// ---------------------------------------------------------------- repository access

fn rev_opt(repo: &dyn Vcs, r: &str) -> Option<String> {
    repo.resolve_commit(r).ok().map(String::from)
}

fn is_ancestor(repo: &dyn Vcs, a: &str, b: &str) -> bool {
    repo.is_ancestor(a, b)
}

/// The commits of a walk, as ids.
fn ids(repo: &dyn Vcs, w: &Walk) -> Result<Vec<String>> {
    Ok(repo.walk(w)?.into_iter().map(String::from).collect())
}

fn count(repo: &dyn Vcs, w: &Walk) -> Result<usize> {
    Ok(repo.count(w)?)
}

/// `x` against `s`: how many commits `x` has that `s` lacks, and the reverse.
fn pair(repo: &dyn Vcs, x: &str, s: &str) -> Result<Pair> {
    let (ahead, behind) = repo.ahead_behind(x, s)?;
    Ok(Pair { ahead, behind })
}

fn short(s: &str) -> &str {
    &s[..s.len().min(8)]
}

/// What `a ^b ^c` means: the commits of `a` that neither `b` nor `c` has.
fn but_not(a: &str, not: &[&str]) -> Range {
    Range {
        include: vec![a.to_string()],
        exclude: not.iter().map(|s| s.to_string()).collect(),
        exclude_remote_refs: false,
    }
}

/// (commit, patch-id) for every non-merge commit of `range`; `None` when the commit has no patch.
fn patch_ids(repo: &dyn Vcs, range: &Range) -> Result<Vec<(String, Option<String>)>> {
    Ok(repo
        .patch_ids(range)?
        .into_iter()
        .map(|(c, p)| (c.into(), p.map(String::from)))
        .collect())
}

struct Meta {
    sha: String,
    subject: String,
    paths: Vec<String>,
}

fn metas(repo: &dyn Vcs, range: &Range) -> Result<Vec<Meta>> {
    let mut out = vec![];
    for id in repo.walk(&Walk::new(range.clone()).merges(Merges::Exclude))? {
        let mut paths = repo.changed_paths(&id)?;
        paths.sort();
        out.push(Meta {
            sha: id.to_string(),
            subject: repo.change(&id)?.subject(),
            paths,
        });
    }
    Ok(out)
}

/// Move a ref, provided it is as `expect` says.
fn set_ref(repo: &dyn Vcs, name: &str, to: &str, expect: Expect, log: Option<&str>) -> Result<()> {
    repo.update_ref(name, to, &expect, log)?;
    Ok(())
}

/// The ref must be at this commit.
fn at(commit: &str) -> Expect {
    Expect::At(CommitId::new(commit))
}

/// The message of a commit, as text.
fn message_of(repo: &dyn Vcs, c: &str) -> Result<String> {
    Ok(repo.change(c)?.message_text())
}

/// The paths that differ between two trees, in path order.
fn names_between(repo: &dyn Vcs, a: &str, b: &str) -> Result<Vec<String>> {
    Ok(repo
        .path_changes(a, b, false)?
        .into_iter()
        .map(|c| c.path)
        .collect())
}

fn subject_of(repo: &dyn Vcs, c: &str) -> String {
    repo.change(c)
        .map(|c| c.subject().trim().to_string())
        .unwrap_or_default()
}

// ---------------------------------------------------------------- the proof

struct Cands {
    on: &'static str,
    range: Range,
}

/// Classify every commit of `only` (the local-only range), against the candidate ranges.
fn classify(repo: &dyn Vcs, only: &Range, cands: &[Cands]) -> Result<Vec<Proof>> {
    let all = ids(
        repo,
        &Walk::new(only.clone()).order(Order::TopologicalOldest),
    )?;
    let merges: BTreeSet<String> = ids(repo, &Walk::new(only.clone()).merges(Merges::Only))?
        .into_iter()
        .collect();
    let mine: BTreeMap<String, Option<String>> = patch_ids(repo, only)?.into_iter().collect();
    let my_meta: BTreeMap<String, Meta> = metas(repo, only)?
        .into_iter()
        .map(|m| (m.sha.clone(), m))
        .collect();
    // candidate indexes
    let mut by_pid: Vec<(String, BTreeMap<String, String>)> = vec![];
    let mut by_key: Vec<(String, BTreeMap<(String, Vec<String>), String>)> = vec![];
    for c in cands {
        let mut p = BTreeMap::new();
        for (sha, pid) in patch_ids(repo, &c.range)? {
            if let Some(pid) = pid {
                p.entry(pid).or_insert(sha);
            }
        }
        by_pid.push((c.on.to_string(), p));
        let mut k = BTreeMap::new();
        for m in metas(repo, &c.range)? {
            k.entry((m.subject, m.paths)).or_insert(m.sha);
        }
        by_key.push((c.on.to_string(), k));
    }
    let mut out = vec![];
    for c in all {
        let subject = my_meta
            .get(&c)
            .map(|m| m.subject.clone())
            .unwrap_or_else(|| subject_of(repo, &c));
        let mut p = Proof {
            commit: c.clone(),
            subject,
            class: "unmatched".into(),
            counterpart: None,
            note: None,
        };
        if merges.contains(&c) {
            p.note = Some("merge commit: has no patch-id, a rebase flattens it".into());
            out.push(p);
            continue;
        }
        let hit = mine.get(&c).cloned().flatten().and_then(|pid| {
            by_pid
                .iter()
                .find_map(|(on, m)| m.get(&pid).map(|s| (on.clone(), s.clone())))
        });
        if let Some((on, sha)) = hit {
            p.class = "patch-equal".into();
            p.counterpart = Some(Counterpart { commit: sha, on });
        } else if let Some(m) = my_meta.get(&c) {
            let key = (m.subject.clone(), m.paths.clone());
            if let Some((on, sha)) = by_key
                .iter()
                .find_map(|(on, k)| k.get(&key).map(|s| (on.clone(), s.clone())))
            {
                p.class = "same-subject-paths".into();
                p.counterpart = Some(Counterpart { commit: sha, on });
                p.note = Some("same subject and touched paths, different patch: not proof".into());
            }
        }
        out.push(p);
    }
    Ok(out)
}

// ---------------------------------------------------------------- worktrees, status, strays

type Wt = Worktree;

fn worktrees(repo: &dyn Vcs) -> Result<Vec<Wt>> {
    Ok(repo.worktrees()?)
}

fn dirty(repo: &dyn Vcs, path: &str) -> Result<Option<Dirty>> {
    let entries = repo.dirty(Path::new(path))?;
    let untracked = entries.iter().filter(|e| e.untracked()).count();
    let tracked = entries.len() - untracked;
    let files = entries
        .iter()
        .map(|e| format!("{}{} {}", e.index, e.worktree, e.path))
        .collect();
    Ok((tracked + untracked > 0).then(|| Dirty {
        worktree: path.to_string(),
        tracked,
        untracked,
        files,
    }))
}

fn strays(repo: &dyn Vcs, wip: &str, wts: &[Wt]) -> Result<Vec<Stray>> {
    let mut out = vec![];
    for (name, tip) in repo.branches()? {
        if name == wip || name.starts_with("stand/") {
            continue;
        }
        let n = count(repo, &Walk::new(Range::local_only(&tip)))?;
        if n > 0 {
            out.push(Stray {
                kind: "branch".into(),
                name,
                tip: tip.into(),
                commits: n,
            });
        }
    }
    for w in wts
        .iter()
        .filter(|w| w.branch.is_none() && !w.prunable && !w.head.is_empty())
    {
        if w.head.chars().all(|c| c == '0') {
            continue; // a bare repo's entry
        }
        let n = count(repo, &Walk::new(Range::local_only(&w.head)))?;
        if n > 0 {
            out.push(Stray {
                kind: "worktree".into(),
                name: w.path.clone(),
                tip: w.head.clone(),
                commits: n,
            });
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------- the stand

/// The plan's text and where it was read from (a file under the repo, else a blob of the wip).
fn plan_text(o: &Opts, wip: &str) -> Option<(String, String)> {
    if let Ok(t) = std::fs::read_to_string(o.repo.join(&o.plan)) {
        return Some((t, o.plan.clone()));
    }
    [
        format!("refs/remotes/{}/{wip}", o.remote),
        format!("refs/heads/{wip}"),
    ]
    .iter()
    .find_map(|r| {
        o.vcs
            .read_text_at(r, &o.plan)
            .ok()
            .map(|t| (t, format!("{r}:{}", o.plan)))
    })
}

fn plan_base(o: &Opts, wip: &str) -> Option<String> {
    let (text, _) = plan_text(o, wip)?;
    let t: toml::Table = toml::from_str(&text).ok()?;
    t.get("meta")?.get("base")?.as_str().map(String::from)
}

/// The stand's ref name and commit.
fn resolve_stand(o: &Opts, wip: &str) -> Result<(String, String)> {
    if let Some(r) = &o.onto {
        for c in [r.clone(), format!("{}/{r}", o.remote)] {
            if let Some(t) = rev_opt(o.vcs, &c) {
                return Ok((c, t));
            }
        }
        bail!("--onto {r}: not a ref in {}", o.repo.display());
    }
    if let Some(b) = plan_base(o, wip) {
        let pre = format!("{}/", o.remote);
        let cands = if b.starts_with(&pre) {
            vec![b.clone()]
        } else {
            vec![format!("{pre}{b}"), b.clone()]
        };
        for c in cands {
            if let Some(t) = rev_opt(o.vcs, &c) {
                return Ok((c, t));
            }
        }
        bail!("the plan's base {b} does not resolve (try --onto)");
    }
    let mut cands = vec![];
    if let Ok(Some(head)) = o.vcs.symbolic_target(&format!("refs/remotes/{}/HEAD", o.remote)) {
        cands.push(head);
    }
    cands.push(format!("{}/main", o.remote));
    cands.push(format!("{}/master", o.remote));
    for c in cands {
        if let Some(t) = rev_opt(o.vcs, &c) {
            return Ok((c, t));
        }
    }
    bail!(
        "no default branch for remote {}: fetch it, or pass --onto",
        o.remote
    )
}

// ---------------------------------------------------------------- the rebase, off to the side

struct Scratch<'a> {
    repo: &'a dyn Vcs,
    dir: tempfile::TempDir,
    path: PathBuf,
}

impl<'a> Scratch<'a> {
    fn new(repo: &'a dyn Vcs, at: &str) -> Result<Scratch<'a>> {
        let dir = tempfile::Builder::new().prefix("cake-stand-").tempdir()?;
        let path = dir.path().join("wt");
        repo.worktree_add(&path, at)?;
        Ok(Scratch { repo, dir, path })
    }
}

impl Drop for Scratch<'_> {
    fn drop(&mut self) {
        let _ = self.repo.worktree_remove(&self.path);
        let _ = &self.dir;
    }
}

/// The merge of `source` and `stand`: the tree (with conflict markers where it conflicts), and each
/// conflicted file with the blob on each side.
fn merge_tree_sides(repo: &dyn Vcs, source: &str, stand: &str) -> Result<(String, Vec<Side>)> {
    let m = repo.merge(source, stand)?;
    let mut sides = vec![];
    for c in m.conflicts {
        let sides_present = [&c.base, &c.ours, &c.theirs];
        let modes: Vec<&str> = sides_present
            .iter()
            .filter_map(|e| e.as_ref())
            .map(|e| e.mode.as_str())
            .collect();
        let any = |v: &str| modes.contains(&v);
        let kind = if any("160000") {
            "gitlink"
        } else if any("120000") {
            "symlink"
        } else if c.base.is_some() && (c.ours.is_none() || c.theirs.is_none()) {
            "modify/delete"
        } else if sides_present
            .iter()
            .filter_map(|e| e.as_ref())
            .any(|e| repo.is_binary(&e.id))
        {
            "binary"
        } else if c.base.is_none() {
            "add/add"
        } else {
            "content"
        };
        sides.push(Side {
            path: c.path.clone(),
            kind: kind.into(),
            base: c.base.as_ref().map(|e| e.id.to_string()),
            wip: c.ours.as_ref().map(|e| e.id.to_string()),
            stand: c.theirs.as_ref().map(|e| e.id.to_string()),
            wip_mode: c.ours.as_ref().map(|e| e.mode.clone()),
            stand_mode: c.theirs.as_ref().map(|e| e.mode.clone()),
            ..Default::default()
        });
    }
    Ok((m.tree.into(), sides))
}

/// [`merge_tree_sides`] with only the conflicted paths.
fn merge_tree(repo: &dyn Vcs, source: &str, stand: &str) -> Result<(String, Vec<String>)> {
    let (t, s) = merge_tree_sides(repo, source, stand)?;
    Ok((t, s.into_iter().map(|x| x.path).collect()))
}

fn rebase_plan(
    o: &Opts,
    stand: &str,
    source: &str,
    source_tip: &str,
    noop: bool,
) -> Result<Rebase> {
    let repo = o.vcs;
    let mut r = Rebase {
        noop,
        source: source.into(),
        source_tip: source_tip.into(),
        replay: vec![],
        dropped: vec![],
        merges_flattened: 0,
        predicted_tip: None,
        predicted_commits: None,
        predicted_tree: None,
        merge_tree: None,
        tree_matches: None,
        conflicts: vec![],
        local_content_missing: vec![],
        remote_content_missing: vec![],
        flatten: None,
    };
    if noop {
        return Ok(r);
    }
    // which commits of the source the stand already has, by patch-id; the rest replay
    let mine = patch_ids(repo, &Range::between(stand, source_tip))?;
    let theirs: BTreeMap<String, String> = patch_ids(repo, &Range::between(source_tip, stand))?
        .into_iter()
        .filter_map(|(c, p)| p.map(|p| (p, c)))
        .collect();
    let in_order: Vec<String> = ids(
        repo,
        &Walk::new(Range::between(stand, source_tip)).order(Order::TopologicalOldest),
    )?;
    let pid: BTreeMap<String, Option<String>> = mine.into_iter().collect();
    let merges: BTreeSet<String> = ids(
        repo,
        &Walk::new(Range::between(stand, source_tip)).merges(Merges::Only),
    )?
    .into_iter()
    .collect();
    for c in in_order {
        if merges.contains(&c) {
            r.merges_flattened += 1;
            continue;
        }
        match pid.get(&c).cloned().flatten().and_then(|p| theirs.get(&p)) {
            Some(on) => r.dropped.push(Dropped {
                commit: c.clone(),
                subject: subject_of(repo, &c),
                on_stand: Some(on.clone()),
                note: None,
            }),
            None => r.replay.push(c),
        }
    }
    let target: String;
    if is_ancestor(repo, stand, source_tip) {
        target = source_tip.to_string();
    } else if r.replay.is_empty() {
        target = stand.to_string();
    } else {
        let sc = Scratch::new(repo, source_tip)?;
        match repo.replay(&sc.path, stand)? {
            Replay::Done(tip) => target = tip.into(),
            Replay::Conflicted {
                stopped_at,
                paths,
                detail,
            } => {
                r.conflicts.push(Conflict {
                    kind: "rebase".into(),
                    commit: stopped_at.map(String::from),
                    files: paths,
                    sides: vec![],
                });
                if r.conflicts[0].files.is_empty() {
                    r.conflicts[0].files = vec![format!("(rebase failed: {detail})")];
                }
                let (mt, mf) = merge_tree(repo, source_tip, stand).unwrap_or_default();
                if !mf.is_empty() {
                    r.conflicts.push(Conflict {
                        kind: "merge".into(),
                        commit: None,
                        files: mf,
                        sides: vec![],
                    });
                }
                if !mt.is_empty() {
                    r.merge_tree = Some(mt);
                }
                return Ok(r);
            }
        }
    }
    let tree: String = repo.resolve_tree(&target)?.into();
    let (mt, mf) = merge_tree(repo, source_tip, stand)?;
    if !mf.is_empty() {
        r.conflicts.push(Conflict {
            kind: "merge".into(),
            commit: None,
            files: mf,
            sides: vec![],
        });
    }
    r.tree_matches = Some(mt == tree);
    r.merge_tree = Some(mt);
    r.predicted_commits = Some(count(repo, &Walk::new(Range::between(stand, &target)))?);
    r.predicted_tree = Some(tree);
    r.predicted_tip = Some(target);
    Ok(r)
}

// ---------------------------------------------------------------- the report

// ---------------------------------------------------------------- flatten

fn tree_of(repo: &dyn Vcs, c: &str) -> Result<String> {
    Ok(repo.resolve_tree(c)?.into())
}

/// The one live side ref of a wip: `stand/wip-bob` for `wip/bob`.
fn side_name(wip: &str) -> String {
    // `/` becomes `-`; a literal `-` or `%` is percent-encoded, so wip/a-b and wip/a/b differ
    let enc: String = wip
        .chars()
        .map(|c| match c {
            '/' => "-".to_string(),
            '-' => "%2d".to_string(),
            '%' => "%25".to_string(),
            c => c.to_string(),
        })
        .collect();
    format!("stand/{enc}")
}

/// Where cake records the exact commit it wrote on a side ref (a hand-made or amended commit
/// cannot pass for it).
fn cake_ref(side: &str) -> String {
    format!("refs/cake/{side}")
}

/// What `--resolve` accepts for a conflicted file, by kind.
fn words(kind: &str) -> &'static str {
    match kind {
        "wip-vs-wip" => "local|remote|merged|deleted",
        "gitlink" | "symlink" => "wip|stand|deleted",
        _ => "wip|stand|merged|deleted",
    }
}

/// The message of the one commit: what it folds, the old tip and the stand (the trailers are
/// what `--resolve` reads back). `sides`: the conflicted files, for a side ref.
#[allow(clippy::too_many_arguments)]
fn flat_message(
    wip: &str,
    stand: &str,
    stand_tip: &str,
    source_tip: &str,
    folded: usize,
    subjects: &[String],
    sides: &[Side],
) -> String {
    let mut m = if !sides.is_empty() {
        format!(
            "CONFLICTED ({} files) {wip} flattened onto {stand}\n\n",
            sides.len()
        )
    } else {
        format!("{wip}, flattened onto {stand}\n\n")
    };
    m.push_str(&format!(
        "One commit: the three-way merge of the old wip {} and the stand {} ({}); {folded} commit(s) of the old wip are folded into it and stay reachable from the old tip.\n\n",
        short(source_tip),
        stand,
        short(stand_tip)
    ));
    for s in subjects {
        m.push_str(&format!("- {s}\n"));
    }
    if folded > subjects.len() {
        m.push_str(&format!("- ... and {} more\n", folded - subjects.len()));
    }
    m.push_str(&format!(
        "\nCake-Stand-Source: {source_tip}\nCake-Stand-Onto: {stand_tip}\n"
    ));
    let d = |x: &Option<String>| x.clone().unwrap_or_else(|| "-".into());
    for s in sides {
        m.push_str(&format!(
            "Cake-Conflict: {} {} {} {} {} {}\n",
            s.kind,
            d(&s.base),
            d(&s.wip),
            d(&s.stand),
            d(&s.remote),
            s.path
        ));
    }
    m
}

/// A commit of `tree` on `parents`, with the author, committer and dates of `ident_from` (what
/// `cake bake` does for slice commits). The same inputs give the same commit.
fn commit_with(
    repo: &dyn Vcs,
    tree: &str,
    parents: &[&str],
    ident_from: &str,
    msg: &str,
) -> Result<String> {
    let id = repo.change(ident_from)?;
    let parents: Vec<String> = parents.iter().map(|p| p.to_string()).collect();
    Ok(repo
        .commit_tree(tree, &parents, &id.author, &id.committer, msg.as_bytes())?
        .into())
}

/// The lines of the plan that name a slice cut by commit (`commit = ...`), if the plan has any.
fn plan_by_commit(o: &Opts, wip: &str) -> Option<String> {
    let (text, at) = plan_text(o, wip)?;
    let t: toml::Table = toml::from_str(&text).ok()?;
    let any = t
        .get("slice")?
        .as_array()?
        .iter()
        .any(|s| s.get("commit").is_some());
    if !any {
        return None;
    }
    let line = text
        .lines()
        .position(|l| l.trim_start().starts_with("commit") && l.contains('='))
        .map(|i| i + 1)
        .unwrap_or(0);
    Some(format!("{at}:{line}"))
}

/// The `Cake-Conflict` trailer lines of a side commit.
fn conflict_trailers(sides: &[Side]) -> String {
    let d = |x: &Option<String>| x.clone().unwrap_or_else(|| "-".into());
    sides
        .iter()
        .map(|s| {
            format!(
                "Cake-Conflict: {} {} {} {} {} {}\n",
                s.kind,
                d(&s.base),
                d(&s.wip),
                d(&s.stand),
                d(&s.remote),
                s.path
            )
        })
        .collect()
}

/// `--flatten`: the new wip is the stand plus one commit whose tree is the three-way merge of the
/// wip and the stand. No rebase, so history shape cannot conflict. When the local and remote wips
/// have diverged both are carried, in two stages so paths stay tracked: **stage 1** merges the
/// two wips alone (their conflicts are the first decisions, and the side ref holds only that
/// merge); once those are resolved the merge is recorded (`refs/cake/merged/<side>`) and **stage
/// 2** merges it with the stand, whose conflicts are ordinary wip-vs-stand ones (with rename
/// detection). `merged`: the resolved stage-1 merge commit, when `--resolve` just made one.
fn flatten_plan(
    o: &Opts,
    wip: &str,
    stand: &str,
    stand_tip: &str,
    local: Option<&str>,
    remote: Option<&str>,
    merged: Option<&str>,
) -> Result<Rebase> {
    let repo = o.vcs;
    let recorded = |l: &str, r: &str| -> Option<String> {
        let m = rev_opt(repo, &format!("refs/cake/merged/{}", side_name(wip)))?;
        let ps = repo.change(&m).ok()?.parents;
        (ps == [l, r]).then_some(m)
    };
    let (label, src_tip, merged_wips): (&str, String, Option<(String, String)>) = match (
        local, remote,
    ) {
        (Some(l), Some(r)) if merged.is_some() => {
            ("merged", merged.unwrap().into(), Some((l.into(), r.into())))
        }
        (Some(l), Some(r)) if l == r || is_ancestor(repo, r, l) => ("local", l.into(), None),
        (Some(l), Some(r)) if is_ancestor(repo, l, r) => ("remote", r.into(), None),
        // a wip that is a flatten the other went into already carries it (recorded by cake)
        (Some(l), Some(r)) if carried_by(repo, stand_tip, l, r) => ("local", l.into(), None),
        (Some(l), Some(r)) if carried_by(repo, stand_tip, r, l) => ("remote", r.into(), None),
        (Some(l), Some(r)) => {
            let (t, mut sides) = merge_tree_sides(repo, l, r)?;
            if sides.is_empty() {
                let msg = format!(
                    "merge of the local and remote {wip} wips\n\nCake-Stand-Local: {l}\nCake-Stand-Remote: {r}\n"
                );
                let m = commit_with(repo, &t, &[l, r], l, &msg)?;
                ("merged", m, Some((l.to_string(), r.to_string())))
            } else if let Some(m) = recorded(l, r) {
                ("merged", m, Some((l.to_string(), r.to_string())))
            } else {
                // stage 1: the two wips disagree; that is decided before the stand is looked at
                for s in sides.iter_mut() {
                    s.kind = "wip-vs-wip".into();
                    s.remote = s.stand.take();
                    s.remote_mode = s.stand_mode.take();
                    s.preferred = o.from.clone();
                }
                let msg = format!(
                    "CONFLICTED ({} files) the local and remote {wip} wips (stage 1 of flatten)\n\nThe two wips disagree; decide these first, then the merge with {stand} is made.\n\nCake-Stand-Stage: 1\nCake-Stand-Source: {l}+{r}\nCake-Stand-Local: {l}\nCake-Stand-Remote: {r}\n{}",
                    sides.len(),
                    conflict_trailers(&sides)
                );
                let commit = commit_with(repo, &t, &[l], l, &msg)?;
                return Ok(Rebase {
                    noop: false,
                    source: "merged".into(),
                    source_tip: format!("{l}+{r}"),
                    replay: vec![],
                    dropped: vec![],
                    merges_flattened: 0,
                    predicted_tip: None,
                    predicted_commits: None,
                    predicted_tree: None,
                    merge_tree: Some(t),
                    tree_matches: None,
                    conflicts: vec![Conflict {
                        kind: "merge".into(),
                        commit: None,
                        files: sides.iter().map(|s| s.path.clone()).collect(),
                        sides,
                    }],
                    local_content_missing: vec![],
                    remote_content_missing: vec![],
                    flatten: Some(Flat {
                        folded: 0,
                        subjects: vec![],
                        commit: Some(commit),
                        merged_wips: Some((l.to_string(), r.to_string())),
                        stage: 1,
                        side: side_name(wip),
                    }),
                });
            }
        }
        (Some(l), None) => ("local", l.into(), None),
        (None, Some(r)) => ("remote", r.into(), None),
        (None, None) => bail!("no wip"),
    };
    let (mt, mut sides) = merge_tree_sides(repo, &src_tip, stand_tip)?;
    sides.sort_by(|a, b| a.path.cmp(&b.path));
    let ahead = Range::between(stand_tip, &src_tip);
    let folded = count(repo, &Walk::new(ahead.clone()))?;
    let mut subjects: Vec<String> = vec![];
    for c in repo.walk(&Walk::new(ahead.clone()).limit(40))? {
        subjects.push(repo.change(&c)?.subject());
    }
    subjects.retain(|s| !s.is_empty());
    let merges = count(repo, &Walk::new(ahead).merges(Merges::Only))?;
    let mut r = Rebase {
        noop: false,
        source: label.into(),
        source_tip: src_tip.clone(),
        replay: vec![],
        dropped: vec![],
        merges_flattened: merges,
        predicted_tip: None,
        predicted_commits: None,
        predicted_tree: None,
        merge_tree: Some(mt.clone()),
        tree_matches: None,
        conflicts: vec![],
        local_content_missing: vec![],
        remote_content_missing: vec![],
        flatten: Some(Flat {
            folded,
            subjects: subjects.clone(),
            commit: None,
            merged_wips,
            stage: 2,
            side: side_name(wip),
        }),
    };
    // already flattened: the local wip is the stand plus at most one commit with this very tree
    if let Some(l) = local
        && sides.is_empty()
        && is_ancestor(repo, stand_tip, l)
        && tree_of(repo, l)? == mt
        && count(repo, &Walk::new(Range::between(stand_tip, l)))? <= 1
    {
        r.noop = true;
        return Ok(r);
    }
    let msg = flat_message(wip, stand, stand_tip, &src_tip, folded, &subjects, &sides);
    if !sides.is_empty() {
        let commit = commit_with(repo, &mt, &[stand_tip], &src_tip, &msg)?;
        r.conflicts.push(Conflict {
            kind: "merge".into(),
            commit: None,
            files: sides.iter().map(|s| s.path.clone()).collect(),
            sides,
        });
        if let Some(f) = r.flatten.as_mut() {
            f.commit = Some(commit);
        }
        return Ok(r);
    }
    let (tip, commits) = if tree_of(repo, stand_tip)? == mt {
        // the stand already has everything the wip has
        (stand_tip.to_string(), 0)
    } else {
        (commit_with(repo, &mt, &[stand_tip], &src_tip, &msg)?, 1)
    };
    r.tree_matches = Some(tree_of(repo, &tip)? == mt);
    if let Some(f) = r.flatten.as_mut() {
        f.commit = Some(tip.clone());
    }
    r.predicted_commits = Some(commits);
    r.predicted_tree = Some(mt);
    r.predicted_tip = Some(tip);
    Ok(r)
}
/// Whether `tip`'s own commits (above the stand) include a flatten that cake made from `other` or
/// from something that contains it. cake records that under `refs/cake/flat/<commit>` when it
/// applies a flatten; a commit message cannot say it (anyone can write a trailer).
fn carried_by(repo: &dyn Vcs, stand_tip: &str, tip: &str, other: &str) -> bool {
    let Ok(l) = ids(repo, &Walk::new(Range::between(stand_tip, tip)).limit(20)) else {
        return false;
    };
    l.iter().any(|c| {
        rev_opt(repo, &format!("refs/cake/flat/{c}"))
            .is_some_and(|src| is_ancestor(repo, other, &src))
    })
}

fn trailer(msg: &str, key: &str) -> Option<String> {
    msg.lines()
        .find_map(|l| l.strip_prefix(&format!("{key}: ")))
        .map(|s| s.trim().to_string())
}

/// The blob (or gitlink) a tree holds at `path`, if any.
fn entry_at(repo: &dyn Vcs, tree_ish: &str, path: &str) -> Option<String> {
    repo.id_at(tree_ish, path).ok().flatten().map(String::from)
}

/// A text file with leftover conflict markers.
fn has_markers(repo: &dyn Vcs, oid: &str) -> bool {
    let Ok(raw) = repo.read_blob(&ObjectId::new(oid)) else {
        return false;
    };
    raw.split(|b| *b == b'\n').any(|l| {
        let l = l.strip_suffix(b"\r").unwrap_or(l);
        l.starts_with(b"<<<<<<< ") || l.starts_with(b">>>>>>> ") || l == b"======="
    })
}

/// What a person or agent made of the conflicted side ref, checked. The side ref must descend
/// (first parent) from the exact commit cake wrote (recorded under `refs/cake/`), and on top of
/// it must carry one `Cake-Resolved: <path> = <choice>` trailer per conflicted file, each
/// verified against the tree. `r` is the recomputed plan of the same stage (`stage` 1: the two
/// wips only; 2: the merge with the stand). Returns the reasons to refuse and, when there are
/// none, the resolved tree.
fn verify_side(
    o: &Opts,
    stand: &str,
    stand_tip: &str,
    side: &str,
    r: &Rebase,
    stage: u8,
) -> Result<(Vec<String>, Option<String>)> {
    let repo = o.vcs;
    let side = side.strip_prefix("refs/heads/").unwrap_or(side);
    let mut why = vec![];
    let Some(tip) = rev_opt(repo, &format!("refs/heads/{side}")) else {
        return Ok((vec![format!("{side} is not a branch")], None));
    };
    let Some(s0) = rev_opt(repo, &cake_ref(side)) else {
        return Ok((
            vec![format!(
                "{side} was not written by `cake stand --flatten` (no {})",
                cake_ref(side)
            )],
            None,
        ));
    };
    let chain = ids(
        repo,
        &Walk::new(but_not(&tip, &[&format!("{s0}^")]))
            .first_parent()
            .order(Order::Oldest),
    )?;
    if chain.first().map(String::as_str) != Some(s0.as_str()) {
        return Ok((
            vec![format!(
                "{side} does not descend, by first parent, from the commit cake wrote ({}): it was amended or replaced",
                short(&s0)
            )],
            None,
        ));
    }
    let msg = message_of(repo, &s0)?;
    let its_stage: u8 = if trailer(&msg, "Cake-Stand-Stage").as_deref() == Some("1") {
        1
    } else {
        2
    };
    if its_stage != stage {
        return Ok((
            vec![if its_stage == 1 {
                format!(
                    "{side} holds the first decisions (the two wips disagree), but they no longer do: run --flatten --apply again"
                )
            } else {
                format!(
                    "the two wips disagree and that is decided first, but {side} holds the later stage: run --flatten --apply again"
                )
            }],
            None,
        ));
    }
    if trailer(&msg, "Cake-Stand-Source").as_deref() != Some(&r.source_tip) {
        why.push(format!(
            "{side} was made from {}, but the wip to move is now {}: run --flatten --apply again",
            trailer(&msg, "Cake-Stand-Source").unwrap_or_default(),
            r.source_tip
        ));
    }
    if stage == 2 && trailer(&msg, "Cake-Stand-Onto").as_deref() != Some(stand_tip) {
        why.push(format!(
            "{side} was made on a different stand than {stand} ({}): run --flatten --apply again, or --resolve {side} --restack to carry the decisions over",
            short(stand_tip)
        ));
    }
    let Some(merge_tree) = r.merge_tree.clone() else {
        return Ok((vec!["no merge to resolve".into()], None));
    };
    if tree_of(repo, &s0)? != merge_tree {
        why.push("the commit cake wrote on the side ref is not the recomputed merge: run --flatten --apply again".into());
    }
    let sides: Vec<Side> = r.conflicts.iter().flat_map(|c| c.sides.clone()).collect();
    if sides.is_empty() {
        why.push("nothing conflicts any more: use --flatten --apply".into());
    }
    // the claims: Cake-Resolved trailers on the commits above the one cake wrote
    let mut claims: BTreeMap<String, String> = BTreeMap::new();
    for c in chain.iter().skip(1) {
        let m = message_of(repo, c)?;
        for l in m.lines() {
            if let Some(v) = l.strip_prefix("Cake-Resolved: ")
                && let Some((p, w)) = v.rsplit_once(" = ")
            {
                claims.insert(p.to_string(), w.trim().to_string());
            }
        }
    }
    let known: BTreeSet<&str> = sides.iter().map(|s| s.path.as_str()).collect();
    for p in claims.keys().filter(|p| !known.contains(p.as_str())) {
        why.push(format!(
            "Cake-Resolved names {p}, which is not a conflicted file"
        ));
    }
    let undecided: Vec<&Side> = sides
        .iter()
        .filter(|s| !claims.contains_key(&s.path))
        .collect();
    if !undecided.is_empty() {
        why.push(format!(
            "undecided: add a commit on {side} whose message has, for each of these files, one line:\n{}",
            undecided
                .iter()
                .map(|s| format!("    Cake-Resolved: {} = {}", s.path, words(&s.kind)))
                .collect::<Vec<_>>()
                .join("\n")
        ));
    }
    let tip_tree = tree_of(repo, &tip)?;
    for s in &sides {
        let Some(word) = claims.get(&s.path) else {
            continue;
        };
        let here = entry_at(repo, &tip, &s.path);
        let here_mode = mode_at(repo, &tip, &s.path);
        let wvw = s.kind == "wip-vs-wip";
        // the blob and mode a claim stands for
        let target: Option<(Option<&String>, &Option<String>)> = match word.as_str() {
            "wip" if !wvw => Some((s.wip.as_ref(), &s.wip_mode)),
            "stand" if !wvw => Some((s.stand.as_ref(), &s.stand_mode)),
            "local" if wvw => Some((s.wip.as_ref(), &s.wip_mode)),
            "remote" if wvw => Some((s.remote.as_ref(), &s.remote_mode)),
            _ => None,
        };
        let a_side_deleted = s.wip.is_none() || s.stand.is_none() || (wvw && s.remote.is_none());
        let ok = match (word.as_str(), target) {
            (_, Some((Some(want), mode))) => {
                here.as_ref() == Some(want) && (mode.is_none() || here_mode == *mode)
            }
            (_, Some((None, _))) => false,
            // a deletion must be one of the conflict's own sides, or the file must be in the
            // unresolved tree for the resolver to have removed it
            ("deleted", None) => {
                here.is_none() && (a_side_deleted || entry_at(repo, &s0, &s.path).is_some())
            }
            ("merged", None) if !matches!(s.kind.as_str(), "gitlink" | "symlink") => match &here {
                Some(h) => {
                    Some(h) != s.wip.as_ref()
                        && Some(h) != s.stand.as_ref()
                        && Some(h) != s.remote.as_ref()
                        && Some(h) != entry_at(repo, &s0, &s.path).as_ref()
                        && (s.kind == "binary" || !has_markers(repo, h))
                }
                None => false,
            },
            _ => false,
        };
        if !ok {
            why.push(format!(
                "{}: the claim `{word}` does not hold for the resolved tree (kind {}; use one of {}; the blob and the file mode must match the side; a merged text file must differ from every side and from the unresolved one and have no conflict markers)",
                s.path,
                s.kind,
                words(&s.kind)
            ));
        }
    }
    // the invariant: outside the conflicted files the tree is the recomputed merge, unchanged
    let changed = names_between(repo, &merge_tree, &tip_tree)?;
    let outside: Vec<&String> = changed
        .iter()
        .filter(|p| !known.contains(p.as_str()))
        .collect();
    if !outside.is_empty() {
        why.push(format!(
            "the resolution changed files that were not conflicted: {}",
            outside
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if why.is_empty() {
        Ok((why, Some(tip_tree)))
    } else {
        Ok((why, None))
    }
}

/// `--resolve` of a stage-2 side ref (the merge with the stand): the one commit to move the wip to.
fn resolve_side(
    o: &Opts,
    wip: &str,
    stand: &str,
    stand_tip: &str,
    side: &str,
    r: &mut Rebase,
) -> Result<Vec<String>> {
    let repo = o.vcs;
    let (why, tree) = verify_side(o, stand, stand_tip, side, r, 2)?;
    let Some(tip_tree) = tree else {
        return Ok(why);
    };
    let (folded, subjects) = match &r.flatten {
        Some(f) => (f.folded, f.subjects.clone()),
        None => (0, vec![]),
    };
    let m = flat_message(wip, stand, stand_tip, &r.source_tip, folded, &subjects, &[]);
    let commit = commit_with(repo, &tip_tree, &[stand_tip], &r.source_tip, &m)?;
    r.conflicts.clear();
    r.predicted_tip = Some(commit.clone());
    r.predicted_tree = Some(tip_tree);
    r.predicted_commits = Some(1);
    // verified: each conflicted file decided and checked, nothing else differs from the merge
    r.tree_matches = Some(true);
    if let Some(f) = r.flatten.as_mut() {
        f.commit = Some(commit);
    }
    Ok(vec![])
}

pub fn report(o: &Opts) -> Result<Report> {
    let repo = o.vcs;
    if o.restack && o.resolve.is_none() {
        bail!("--restack goes with --resolve <side ref>");
    }
    if let Some(fr) = &o.from {
        if !o.flatten && o.resolve.is_none() {
            bail!(
                "--from goes with --flatten (it only labels the preferred side of a wip-vs-wip decision)"
            );
        }
        if fr != "local" && fr != "remote" {
            bail!("--from {fr}: expected local or remote");
        }
    }
    let wip = match &o.wip {
        Some(w) => {
            let w = w.strip_prefix("refs/heads/").unwrap_or(w).to_string();
            let ok = !w.starts_with('-') && w != "HEAD" && repo.is_branch_name(&w);
            if !ok {
                bail!("--wip {w}: not a branch name");
            }
            w
        }
        None => match repo.current_branch()? {
            Some(b) => b,
            None => bail!("the checkout is not on a branch: pass --wip"),
        },
    };
    let (stand, stand_tip) = resolve_stand(o, &wip)?;
    let local = rev_opt(repo, &format!("refs/heads/{wip}"));
    let remote = rev_opt(repo, &format!("refs/remotes/{}/{wip}", o.remote));
    if local.is_none() && remote.is_none() {
        bail!("no wip branch {wip}, locally or at {}", o.remote);
    }
    let remote_vs_stand = remote
        .as_deref()
        .map(|r| pair(repo, r, &stand_tip))
        .transpose()?;
    let local_vs_stand = local
        .as_deref()
        .map(|l| pair(repo, l, &stand_tip))
        .transpose()?;
    let local_vs_remote = match (&local, &remote) {
        (Some(l), Some(r)) => Some(pair(repo, l, r)?),
        _ => None,
    };

    // the proof: what is on the local wip and not on the remote wip
    let mut proof = vec![];
    if let Some(l) = &local {
        match &remote {
            Some(r) => {
                proof = classify(
                    repo,
                    &but_not(l, &[r, &stand_tip]),
                    &[
                        Cands {
                            on: "remote-wip",
                            range: Range::between(l, r),
                        },
                        Cands {
                            on: "stand",
                            range: Range::between(l, &stand_tip),
                        },
                    ],
                )?;
            }
            None => {
                proof = classify(
                    repo,
                    &but_not(l, &[&stand_tip]),
                    &[Cands {
                        on: "stand",
                        range: Range::between(l, &stand_tip),
                    }],
                )?;
            }
        }
    }
    let mut proven = proof.iter().all(|p| p.class == "patch-equal");

    // uncommitted work: the checkout, and the worktree that holds the wip
    let wts = worktrees(repo)?;
    let mut uncommitted = vec![];
    let mut seen = BTreeSet::new();
    let here = repo
        .top_level()
        .ok()
        .map(|p| p.to_string_lossy().into_owned());
    let holder = wts
        .iter()
        .find(|w| w.branch.as_deref() == Some(&wip))
        .map(|w| w.path.clone());
    for p in here.iter().chain(holder.iter()) {
        if seen.insert(std::fs::canonicalize(p).unwrap_or_else(|_| PathBuf::from(p))) {
            uncommitted.extend(dirty(repo, p)?);
        }
    }
    let unpushed_elsewhere = strays(repo, &wip, &wts)?;

    // what --apply would do
    let flat = o.flatten || o.resolve.is_some();
    let (src, src_tip) = match (&local, &remote) {
        (Some(l), Some(r)) if l == r || is_ancestor(repo, r, l) => ("local", l.clone()),
        (_, Some(r)) => ("remote", r.clone()),
        (Some(l), None) => ("local", l.clone()),
        (None, None) => unreachable!(),
    };
    let noop = match &local {
        Some(l) if is_ancestor(repo, &stand_tip, l) => match &remote {
            None => true,
            Some(r) => repo.cherry(l, r)?.iter().all(|(_, equivalent)| *equivalent),
        },
        _ => false,
    };
    let mut resolve_problems = vec![];
    let mut rebase = if flat {
        let mut p = flatten_plan(
            o,
            &wip,
            &stand,
            &stand_tip,
            local.as_deref(),
            remote.as_deref(),
            None,
        )?;
        let stage1 = p.flatten.as_ref().is_some_and(|f| f.stage == 1);
        if let (Some(side), false) = (&o.resolve, o.restack) {
            if stage1 {
                // the two wips disagree: their decisions come first; once they hold, go on to the
                // merge with the stand in the same run
                let (why, tree) = verify_side(o, &stand, &stand_tip, side, &p, 1)?;
                match (tree, &p.flatten) {
                    (Some(t), Some(f)) if why.is_empty() => {
                        let (l, r) = f.merged_wips.clone().unwrap();
                        let m = commit_with(
                            repo,
                            &t,
                            &[&l, &r],
                            &l,
                            &format!(
                                "merge of the local and remote {wip} wips (decided)\n\nCake-Stand-Local: {l}\nCake-Stand-Remote: {r}\n"
                            ),
                        )?;
                        p = flatten_plan(
                            o,
                            &wip,
                            &stand,
                            &stand_tip,
                            local.as_deref(),
                            remote.as_deref(),
                            Some(&m),
                        )?;
                    }
                    _ => resolve_problems = why,
                }
            } else {
                resolve_problems = resolve_side(o, &wip, &stand, &stand_tip, side, &mut p)?;
            }
        }
        p
    } else {
        rebase_plan(o, &stand_tip, src, &src_tip, noop)?
    };
    // when the remote wip replaces the local one, the result must already hold everything the old
    // local tip has: merging that tip into the result changes nothing (patch-ids can be fooled by
    // a later revert on the stand; this cannot)
    // (a side that is an ancestor of the source is part of it: nothing to check)
    if let (true, false, Some(l), Some(res)) =
        (src == "remote", flat, &local, &rebase.predicted_tip)
        && !is_ancestor(repo, l, &src_tip)
    {
        rebase.local_content_missing = content_missing(repo, res, l)?;
        // a patch the stand landed and later reverted proves nothing: the content is what counts
        if !rebase.local_content_missing.is_empty() {
            proven = false;
        }
    }

    let mut refusals = resolve_problems;
    // the backstop: whatever happened above, a result that adds conflict markers the stand does not
    // have is never moved to
    if let Some(res) = &rebase.predicted_tip {
        let hits = crate::tree::conflict_markers(repo, &stand_tip, res)?;
        if !hits.is_empty() {
            refusals.push(format!(
                "the result would commit conflict markers that the stand does not have: {}{}",
                hits.iter().take(5).cloned().collect::<Vec<_>>().join("; "),
                if hits.len() > 5 {
                    format!(" ... and {} more", hits.len() - 5)
                } else {
                    String::new()
                }
            ));
        }
    }
    if flat {
        if let Some(at) = plan_by_commit(o, &wip) {
            refusals.push(format!(
                "the plan cuts slices by commit (`commit =` at {at}): flattening would rewrite the commits those slices are cut from; use the rebase mode (without --flatten)"
            ));
        }
        for c in &rebase.conflicts {
            for s in c.sides.iter().filter(|s| s.path.contains('\n')) {
                refusals.push(format!(
                    "the conflicted path {:?} contains a newline, so a Cake-Resolved trailer cannot name it: rename that file on the wip and run again, or use the rebase mode (without --flatten)",
                    s.path
                ));
            }
        }
        if !rebase.conflicts.is_empty() {
            if let Some(b) = ref_blocker(repo, &side_name(&wip)) {
                refusals.push(format!(
                    "a branch named {b} blocks the side ref {}: rename or remove it first",
                    side_name(&wip)
                ));
            }
        }
    }
    if !rebase.remote_content_missing.is_empty() {
        refusals.push(format!(
            "the remote wip has content the result lacks (merging it into the result would change {}): flattening would drop it",
            rebase.remote_content_missing.join(", ")
        ));
    }
    for w in &wts {
        if rebasing_branch(repo, &w.path).as_deref() == Some(&format!("refs/heads/{wip}")) {
            refusals.push(format!(
                "{} is in the middle of a rebase of {wip}: finish or abort it first",
                w.path
            ));
        }
    }
    if !rebase.noop && rebase.predicted_tip.is_some() {
        if let Some(b) = ref_blocker(repo, "backup/wip-x") {
            refusals.push(format!("a branch named {b} blocks the backup branch backup/wip-<UTC>: rename or remove it first"));
        }
    }
    if !rebase.local_content_missing.is_empty() {
        refusals.push(format!(
            "the old local wip has content the result lacks (merging it into the result would change {}): replacing the local wip would lose it",
            rebase.local_content_missing.join(", ")
        ));
    }
    if let (Some(h), Some(l), Some(res)) = (&holder, &local, &rebase.predicted_tip) {
        let clash = overwrite_clashes(repo, h, l, res)?;
        if !clash.is_empty() {
            refusals.push(format!(
                "the result adds paths that exist on disk, untracked or ignored, in {h}: {} (resetting would overwrite them)",
                clash.join(", ")
            ));
        }
    }
    for d in &uncommitted {
        refusals.push(format!(
            "uncommitted changes in {}: {} tracked, {} untracked",
            d.worktree, d.tracked, d.untracked
        ));
    }
    if src == "remote" && local.is_some() && !flat {
        for p in proof.iter().filter(|p| p.class != "patch-equal") {
            let what = if p.class == "unmatched" {
                "UNMATCHED"
            } else {
                "only similar to a remote commit"
            };
            refusals.push(format!(
                "local commit {} {:?} is {what}: replacing the local wip with the remote wip would lose it",
                short(&p.commit),
                p.subject
            ));
        }
    }
    // a flatten carries its conflicts to a side ref as decisions; a rebase refuses on them
    for c in rebase.conflicts.iter().filter(|_| !flat) {
        refusals.push(format!(
            "predicted {} conflict{} in {}",
            c.kind,
            c.commit
                .as_deref()
                .map(|x| format!(" at {}", short(x)))
                .unwrap_or_default(),
            c.files.join(", ")
        ));
    }
    if rebase.tree_matches == Some(false) {
        refusals.push(format!(
            "the rebased tree {} is not the three-way merge of the old wip and the stand {}",
            rebase.predicted_tree.as_deref().unwrap_or("?"),
            rebase.merge_tree.as_deref().unwrap_or("?")
        ));
    }
    let clean = (proven || flat)
        && refusals.is_empty()
        && uncommitted.is_empty()
        && rebase.conflicts.is_empty()
        && rebase.tree_matches != Some(false);
    let live_side =
        rev_opt(repo, &format!("refs/heads/{}", side_name(&wip))).map(|_| side_name(&wip));
    Ok(Report {
        repo: o.repo.display().to_string(),
        wip,
        remote: o.remote.clone(),
        stand,
        stand_tip,
        remote_tip: remote,
        local_tip: local,
        remote_vs_stand,
        local_vs_stand,
        local_vs_remote,
        proof,
        proven,
        uncommitted,
        unpushed_elsewhere,
        rebase,
        refusals,
        clean,
        applied: None,
        mode: if o.apply { "apply" } else { "dry-run" }.into(),
        error: None,
        side_ref: None,
        live_side_ref: live_side,
        restacked: None,
    })
}

/// The branch ref a worktree is in the middle of rebasing, if any.
fn rebasing_branch(repo: &dyn Vcs, worktree: &str) -> Option<String> {
    repo.rebasing_branch(Path::new(worktree)).ok().flatten()
}

/// Paths where `old` has content that `result` lacks: the conflicts, or what changes when `old`
/// is merged into `result`.
fn content_missing(repo: &dyn Vcs, result: &str, old: &str) -> Result<Vec<String>> {
    let (t, conflicts) = merge_tree(repo, result, old)?;
    if !conflicts.is_empty() {
        return Ok(conflicts);
    }
    let rt = repo.resolve_tree(result)?;
    if rt == t {
        return Ok(vec![]);
    }
    names_between(repo, &rt, &t)
}

// ---------------------------------------------------------------- apply

fn utc(ts: u64) -> String {
    let (days, secs) = ((ts / 86400) as i64, ts % 86400);
    // civil from days (Howard Hinnant)
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + (m <= 2) as i64;
    format!(
        "{y:04}{m:02}{d:02}-{:02}{:02}{:02}",
        secs / 3600,
        secs % 3600 / 60,
        secs % 60
    )
}

/// Do what `r` predicted. Refuses (changing nothing) when `r.refusals` is not empty.
pub fn apply(o: &Opts, r: &mut Report) -> Result<()> {
    if !r.refusals.is_empty() {
        bail!("refused, nothing changed:\n  {}", r.refusals.join("\n  "));
    }
    if r.rebase.noop {
        return Ok(());
    }
    let repo = o.vcs;
    if o.restack && !r.rebase.conflicts.is_empty() {
        return restack(o, r);
    }
    if let (false, Some(f)) = (r.rebase.conflicts.is_empty(), r.rebase.flatten.as_ref()) {
        // decisions remain: the conflicted result goes to a side ref, the wip and every checkout stay
        let c = f
            .commit
            .clone()
            .ok_or_else(|| anyhow!("no conflicted result"))?;
        // one live side ref per wip, and the exact commit cake wrote is recorded under refs/cake/
        let name = side_name(&r.wip);
        let (head, cref) = (format!("refs/heads/{name}"), cake_ref(&name));
        let (existing, s0) = (rev_opt(repo, &head), rev_opt(repo, &cref));
        if r.rebase.source == "merged" && f.stage == 2 {
            // the stage-1 decisions are final: remember the merge of the two wips
            set_ref(
                repo,
                &format!("refs/cake/merged/{name}"),
                &r.rebase.source_tip,
                Expect::Any,
                None,
            )?;
        }
        match (&existing, &s0) {
            (Some(_), Some(s)) if *s == c => {}
            (Some(e), Some(s)) if e == s => {
                set_ref(repo, &head, &c, at(e), Some("cake stand"))?;
                set_ref(repo, &cref, &c, at(s), None)?;
            }
            (Some(e), _)
                if o.resolve
                    .as_deref()
                    .map(|s| s.strip_prefix("refs/heads/").unwrap_or(s))
                    == Some(name.as_str()) =>
            {
                // stage 1 was resolved and consumed: keep it, this one is the live side ref now
                let mut keep = format!("{name}-stage1");
                let mut n = 1;
                while rev_opt(repo, &format!("refs/heads/{keep}")).is_some() {
                    n += 1;
                    keep = format!("{name}-stage1-{n}");
                }
                set_ref(repo, &format!("refs/heads/{keep}"), e, Expect::Any, None)?;
                set_ref(repo, &head, &c, at(e), Some("cake stand"))?;
                set_ref(repo, &cref, &c, Expect::Any, None)?;
            }
            (Some(_), _) => bail!(
                "refused, nothing changed: {name} already holds work made on an older merge: finish it with --resolve {name}, or rename the branch"
            ),
            (None, _) => {
                set_ref(repo, &head, &c, Expect::Missing, Some("cake stand"))?;
                set_ref(repo, &cref, &c, Expect::Any, None)?;
            }
        }
        r.side_ref = Some(name);
        return Ok(());
    }
    let new = r
        .rebase
        .predicted_tip
        .clone()
        .ok_or_else(|| anyhow!("no predicted result"))?;
    let tree = r.rebase.predicted_tree.clone().unwrap_or_default();
    if r.rebase.tree_matches != Some(true) {
        bail!("refused, nothing changed: the result is not verified against the three-way merge");
    }
    let wip = r.wip.clone();
    let old_local = r.local_tip.clone();
    // the old tip is kept
    let backup_at = old_local.clone().or(r.remote_tip.clone()).unwrap();
    // the old tip is kept: reuse a backup that already points at it (a second run, or the other
    // side of a race), else create one, create-only
    let backup_for = |at: &str| -> Option<String> {
        repo.branches()
            .ok()?
            .into_iter()
            .find(|(n, tip)| n.starts_with("backup/wip-") && tip.as_str() == at)
            .map(|(n, _)| n)
    };
    let create = |name: &str, at: &str| -> Result<()> {
        repo.update_ref(
            &format!("refs/heads/{name}"),
            at,
            &Expect::Missing,
            Some("cake stand backup"),
        )
        .map_err(|e| {
            anyhow!(
                "refused, nothing changed: could not create {name} (another cake stand run is probably moving this wip right now): {e}"
            )
        })
    };
    let make_backup = |at: &str, suffix: &str| -> Result<String> {
        if let Some(b) = backup_for(at) {
            return Ok(b);
        }
        let mut name = format!("backup/wip-{}{suffix}", utc(o.now));
        let mut n = 1;
        while let Some(there) = rev_opt(repo, &format!("refs/heads/{name}")) {
            if there == at {
                return Ok(name); // the other run of a race made this very backup
            }
            n += 1;
            name = format!("backup/wip-{}-{n}{suffix}", utc(o.now));
        }
        match create(&name, at) {
            Ok(()) => Ok(name),
            // lost a race: the other run made the backup of this very tip
            Err(e) => backup_for(at).ok_or(e),
        }
    };
    let backup = make_backup(&backup_at, "")?;
    // the fetched remote tip too: the push printed below overwrites it
    let backup_remote = match &r.remote_tip {
        Some(rt) if *rt != backup_at => Some(make_backup(rt, "-remote")?),
        _ => None,
    };
    // from here on, any failure names the backup
    let fail = |e: anyhow::Error| anyhow!("{e}; the old tip is kept on {backup}");
    let wts = worktrees(repo)?;
    let holder = wts.iter().find(|w| w.branch.as_deref() == Some(&wip));
    let refname = format!("refs/heads/{wip}");
    // compare-and-swap: a commit made since the report is never lost
    let expect = match &old_local {
        Some(o) => Expect::At(CommitId::new(o.as_str())),
        None => Expect::Missing,
    };
    if repo
        .update_ref(&refname, &new, &expect, Some("cake stand"))
        .is_err()
    {
        bail!(
            "refused: {wip} changed since the report (a commit, or another cake stand run); the wip was not moved. The old tip is kept on {backup}; run again"
        );
    }
    let checkout;
    if let Some(h) = holder {
        // only a worktree that already has the wip checked out is reset; the report refused the
        // uncommitted, untracked and ignored paths the result would overwrite
        if let Err(e) = repo.reset_hard(Path::new(&h.path), &new) {
            // put the ref back as it was (a ref that did not exist is removed again)
            let back = CommitId::new(new.as_str());
            let _ = match &old_local {
                Some(o) => repo.update_ref(&refname, o, &Expect::At(back), None),
                None => repo.delete_ref(&refname, &Expect::At(back)),
            };
            return Err(fail(e.into()));
        }
        checkout = format!("{} is on {wip} and was reset to the result", h.path);
    } else {
        checkout = format!("no checkout has {wip}: every checkout was left as it was");
    }
    // verify what is on disk
    let now = rev_opt(repo, &refname).unwrap_or_default();
    let now_tree: String = repo
        .resolve_tree(&refname)
        .map_err(|e| fail(e.into()))?
        .into();
    if now != new || now_tree != tree {
        bail!("the wip is {now}, expected {new}: the old tip is kept on {backup}");
    }
    if r.rebase.flatten.is_some() && new != r.stand_tip {
        // recorded by cake itself: "this wip is a flatten of that source"
        let _ = repo.update_ref(
            &format!("refs/cake/flat/{new}"),
            &r.rebase.source_tip,
            &Expect::Any,
            None,
        );
    }
    let mut not_done = vec![];
    match &r.remote_tip {
        Some(rt) => not_done.push(format!(
            "git push --force-with-lease={wip}:{rt} {} {wip}",
            r.remote
        )),
        None => not_done.push(format!("git push -u {} {wip}", r.remote)),
    }
    not_done.push(format!(
        "cake sync --onto {} --apply   (the plan: drop what landed, re-base on the stand, re-ice)",
        r.stand
    ));
    not_done
        .push("cake ice   (re-ice the cake on the new wip if the plan's base did not move)".into());
    r.applied = Some(Applied {
        backup,
        backup_remote,
        old_tip: backup_at,
        new_tip: new,
        tree,
        checkout,
        not_done,
    });
    Ok(())
}

// ---------------------------------------------------------------- text

impl Report {
    pub fn text(&self) -> String {
        use std::fmt::Write;
        let mut s = String::new();
        let p = |x: &Option<Pair>| match x {
            Some(x) => format!("ahead {}, behind {}", x.ahead, x.behind),
            None => "-".into(),
        };
        let t = |x: &Option<String>| {
            x.as_deref()
                .map(|x| short(x).to_string())
                .unwrap_or("(none)".into())
        };
        let _ = writeln!(
            s,
            "wip {} on {}; stand {} ({})",
            self.wip,
            self.remote,
            self.stand,
            short(&self.stand_tip)
        );
        let _ = writeln!(
            s,
            "  remote wip {}: {} of the stand",
            t(&self.remote_tip),
            p(&self.remote_vs_stand)
        );
        let _ = writeln!(
            s,
            "  local wip  {}: {} of the stand",
            t(&self.local_tip),
            p(&self.local_vs_stand)
        );
        if self.local_vs_remote.is_some() {
            let _ = writeln!(s, "  local vs remote wip: {}", p(&self.local_vs_remote));
        }
        let _ = writeln!(s, "proof: {} local-only commit(s)", self.proof.len());
        for x in &self.proof {
            let c = match &x.counterpart {
                Some(c) => format!(" = {} on {}", short(&c.commit), c.on),
                None => String::new(),
            };
            let n = x
                .note
                .as_deref()
                .map(|n| format!(" ({n})"))
                .unwrap_or_default();
            let class = match x.class.as_str() {
                "patch-equal" => "(a) patch-equal",
                "same-subject-paths" => "(b) similar",
                _ => "(c) UNMATCHED",
            };
            let _ = writeln!(s, "  {} {class}  {}{c}{n}", short(&x.commit), x.subject);
        }
        let _ = writeln!(
            s,
            "  {}",
            if self.proof.is_empty() {
                "nothing is local-only: the local wip has nothing the remote lacks"
            } else if self.proven {
                "proven: every local-only commit is patch-equal to a remote one"
            } else {
                "NOT proven: the local wip holds commits that are not patch-equal to a remote one"
            }
        );
        if self.uncommitted.is_empty() {
            let _ = writeln!(s, "uncommitted: none");
        }
        for d in &self.uncommitted {
            let _ = writeln!(
                s,
                "uncommitted in {}: {} tracked, {} untracked",
                d.worktree, d.tracked, d.untracked
            );
            for f in d.files.iter().take(20) {
                let _ = writeln!(s, "    {f}");
            }
            if d.files.len() > 20 {
                let _ = writeln!(s, "    ... {} more", d.files.len() - 20);
            }
        }
        if let Some(l) = &self.live_side_ref {
            let _ = writeln!(
                s,
                "side ref of this wip (a conflicted flatten waits there): {l}"
            );
        }
        if self.unpushed_elsewhere.is_empty() {
            let _ = writeln!(
                s,
                "other local branches and worktrees with unpushed commits: none"
            );
        } else {
            let _ = writeln!(
                s,
                "other local work reachable from no remote ref: {}",
                self.unpushed_elsewhere.len()
            );
            for x in &self.unpushed_elsewhere {
                let _ = writeln!(
                    s,
                    "  {} {} tip {} ({} commits)",
                    x.kind,
                    x.name,
                    short(&x.tip),
                    x.commits
                );
            }
        }
        let r = &self.rebase;
        let _ = writeln!(
            s,
            "plan: {} the {} wip ({}) onto {}",
            if r.flatten.is_some() {
                "flatten"
            } else {
                "rebase"
            },
            r.source,
            short(&r.source_tip),
            self.stand
        );
        if r.noop {
            let _ = writeln!(
                s,
                "  nothing to do: the local wip already has the stand and everything the remote wip has"
            );
        } else {
            if let Some(fl) = &r.flatten {
                if fl.stage == 1 {
                    let _ = writeln!(
                        s,
                        "  STAGE 1 of 2: the local and remote wips disagree. Decide these files first (the side ref holds only the merge of the two wips); the merge with the stand follows in the same --resolve run, with its own decisions if any"
                    );
                }
                let _ = writeln!(
                    s,
                    "  one commit on the stand, the three-way merge of the wip and the stand; folds {} commit(s) ({} merge commit(s) among them) that stay reachable from the old tip",
                    fl.folded, r.merges_flattened
                );
            }
            if r.flatten.is_none() {
                let _ = writeln!(
                    s,
                    "  replay {} commit(s), drop {} already on the stand by patch-id{}",
                    r.replay.len(),
                    r.dropped.len(),
                    if r.merges_flattened > 0 {
                        format!(", flatten {} merge commit(s)", r.merges_flattened)
                    } else {
                        String::new()
                    }
                );
                for d in &r.dropped {
                    let _ = writeln!(
                        s,
                        "  drop {} {}  (= {} on the stand)",
                        short(&d.commit),
                        d.subject,
                        d.on_stand.as_deref().map(short).unwrap_or("?")
                    );
                }
            }
            if let (Some(n), Some(tip)) = (r.predicted_commits, &r.predicted_tip) {
                let _ = writeln!(s, "  result: {} on top of the stand, tip {}", n, short(tip));
            }
            match r.tree_matches {
                Some(true) => {
                    let _ = writeln!(
                        s,
                        "  tree check: the result's tree equals the three-way merge of the old wip and the stand ({})",
                        short(r.merge_tree.as_deref().unwrap_or(""))
                    );
                }
                Some(false) => {
                    let _ = writeln!(
                        s,
                        "  tree check FAILED: result {} vs merge {}",
                        r.predicted_tree.as_deref().unwrap_or("?"),
                        r.merge_tree.as_deref().unwrap_or("?")
                    );
                }
                None => {}
            }
            for c in &r.conflicts {
                let _ = writeln!(
                    s,
                    "  {}{}: {} file(s)",
                    if r.flatten.is_some() {
                        "DECISION needed, merge conflict"
                    } else {
                        "predicted conflict"
                    },
                    c.commit
                        .as_deref()
                        .map(|x| format!(" at {}", short(x)))
                        .unwrap_or_default(),
                    c.files.len()
                );
                if c.sides.is_empty() {
                    let _ = writeln!(s, "    {}", c.files.join(", "));
                }
                for d in &c.sides {
                    let b = |x: &Option<String>| {
                        x.as_deref().map(short).unwrap_or("(absent)").to_string()
                    };
                    let wvw = d.kind == "wip-vs-wip";
                    let prefer = d
                        .preferred
                        .as_deref()
                        .map(|p| format!("  (preferred: {p}, not applied)"))
                        .unwrap_or_default();
                    if wvw {
                        let _ = writeln!(
                            s,
                            "    {}  [wip-vs-wip]  base {}  local {}  remote {}{}",
                            d.path,
                            b(&d.base),
                            b(&d.wip),
                            b(&d.remote),
                            prefer
                        );
                    } else {
                        let _ = writeln!(
                            s,
                            "    {}  [{}]  base {}  wip {}  stand {}{}",
                            d.path,
                            d.kind,
                            b(&d.base),
                            b(&d.wip),
                            b(&d.stand),
                            prefer
                        );
                    }
                    let _ = writeln!(
                        s,
                        "      (git show <blob> shows a side)  add to a commit message on the side ref: Cake-Resolved: {} = {}",
                        d.path,
                        words(&d.kind)
                    );
                }
            }
            if r.flatten.is_none() && !r.conflicts.is_empty() && r.merges_flattened > 0 {
                let _ = writeln!(
                    s,
                    "  note: the wip carries {} merge commit(s); a linear rebase drops their conflict resolutions, which is the likely cause",
                    r.merges_flattened
                );
            }
        }
        if let Some(a) = &self.applied {
            let _ = writeln!(
                s,
                "applied: the wip is now {} (tree {}); the old tip {} is on {}; {}",
                short(&a.new_tip),
                short(&a.tree),
                short(&a.old_tip),
                a.backup,
                a.checkout
            );
            let _ = writeln!(s, "not done (yours to run):");
            for x in &a.not_done {
                let _ = writeln!(s, "  {x}");
            }
        } else if let Some(side) = &self.side_ref {
            if let Some(rs) = &self.restacked {
                let _ = writeln!(
                    s,
                    "restacked onto the moved stand: {} decision(s) carried over, {} new",
                    rs.carried.len(),
                    rs.undecided.len()
                );
                for c in &rs.carried {
                    let _ = writeln!(s, "  carried  {c}");
                }
                for u in &rs.undecided {
                    let _ = writeln!(s, "  DECIDE   {u}");
                }
            }
            let _ = writeln!(
                s,
                "decisions remain: the conflicted result is on {side}; the wip {} and every checkout are untouched.\nResolve the files above on {side} (for example `git worktree add <dir> {side}`, edit, then commit there with one Cake-Resolved line per file), then run:\n  cake stand --repo {} --wip {} --flatten --resolve {side} --apply",
                self.wip, self.repo, self.wip
            );
        } else if let Some(e) = &self.error {
            let _ = writeln!(s, "apply failed: {e}");
        } else if !self.refusals.is_empty() {
            let _ = writeln!(
                s,
                "{}",
                if self.mode == "apply" {
                    "refused, nothing changed:"
                } else {
                    "--apply would refuse:"
                }
            );
            for x in &self.refusals {
                let _ = writeln!(s, "  {x}");
            }
        } else if self.mode == "apply" {
            let _ = writeln!(s, "nothing to do: the wip is already on the stand");
        } else if !self.rebase.conflicts.is_empty() {
            let _ = writeln!(
                s,
                "dry run: --apply would write the conflicted result to the one side ref of this wip ({}) and leave the wip and every checkout alone; the decisions above are yours",
                self.rebase
                    .flatten
                    .as_ref()
                    .map(|f| f.side.as_str())
                    .unwrap_or("stand/<wip>")
            );
        } else if !self.rebase.noop {
            let _ = writeln!(
                s,
                "dry run: --apply would move {} to the result (backup/wip-<UTC> keeps the old tip); nothing is pushed",
                self.wip
            );
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::{side_name, utc};

    #[test]
    fn side_ref_names_do_not_collide() {
        assert_eq!(side_name("wip/bob"), "stand/wip-bob");
        assert_ne!(side_name("wip/a-b"), side_name("wip/a/b"));
        assert_ne!(side_name("wip/a%2db"), side_name("wip/a-b"));
    }

    #[test]
    fn the_backup_name_is_utc_date_and_time() {
        assert_eq!(utc(0), "19700101-000000");
        assert_eq!(utc(1795953600), "20261129-120000");
        assert_eq!(utc(1709164799), "20240228-235959");
        assert_eq!(utc(1709251200), "20240301-000000"); // after the leap day
    }
}

/// Paths a `reset --hard` of `holder` (now at `old`) to `new` would overwrite or destroy because
/// they exist on disk but are not tracked at `old`: an added path that exists (untracked or
/// ignored), a file where the result needs a directory (any parent of an added path), a directory
/// with untracked or ignored content where the result needs a file.
fn overwrite_clashes(repo: &dyn Vcs, holder: &str, old: &str, new: &str) -> Result<Vec<String>> {
    let root = Path::new(holder);
    let added: Vec<String> = repo
        .path_changes(old, new, false)?
        .into_iter()
        .filter(|c| matches!(c.kind, ChangeKind::Added | ChangeKind::TypeChanged))
        .map(|c| c.path)
        .collect();
    let tracked = |p: &str| repo.exists_at(old, p);
    let mut out: BTreeSet<String> = BTreeSet::new();
    for p in &added {
        let full = root.join(p);
        // the path itself
        if let Ok(m) = full.symlink_metadata() {
            if m.is_dir() {
                // a directory where the result needs a file: anything in it the old tip does not track
                let under = repo.files_under(old, p)?;
                let known: BTreeSet<&String> = under.iter().collect();
                let mut stack = vec![full.clone()];
                while let Some(d) = stack.pop() {
                    for e in std::fs::read_dir(&d)? {
                        let e = e?;
                        let path = e.path();
                        let rel = path
                            .strip_prefix(root)
                            .unwrap()
                            .to_string_lossy()
                            .to_string();
                        if e.file_type()?.is_dir() {
                            stack.push(path);
                        } else if !known.contains(&rel) {
                            out.insert(rel);
                        }
                    }
                }
            } else if !tracked(p) {
                out.insert(p.clone());
            }
        }
        // a file (or symlink) where the result needs a directory
        let parts: Vec<&str> = p.split('/').collect();
        for i in 1..parts.len() {
            let prefix = parts[..i].join("/");
            if let Ok(m) = root.join(&prefix).symlink_metadata()
                && !m.is_dir()
                && !tracked(&prefix)
            {
                out.insert(prefix);
            }
        }
    }
    Ok(out.into_iter().collect())
}

/// An existing branch that would block creating `name` (`backup/wip-x` is blocked by a branch
/// called `backup`, or `backup/wip`): `name`'s leading path prefixes exist as branches.
fn ref_blocker(repo: &dyn Vcs, name: &str) -> Option<String> {
    let parts: Vec<&str> = name.split('/').collect();
    (1..parts.len())
        .map(|i| parts[..i].join("/"))
        .find(|p| rev_opt(repo, &format!("refs/heads/{p}")).is_some())
}

/// The mode (`100644`, `120000`, `160000`, ...) a tree holds at `path`, if any.
fn mode_at(repo: &dyn Vcs, tree_ish: &str, path: &str) -> Option<String> {
    repo.mode_at(tree_ish, path).ok().flatten()
}

/// `--resolve <side ref> --restack`: the stand moved under a side ref that holds decisions.
/// Recompute the merge on the new stand (already done in `r`), write it as the new side commit,
/// and replay on top of it the decisions whose base, wip, stand and remote blobs are unchanged;
/// list only the new ones. The old side commit stays reachable from the reflog only if nothing
/// else points at it: nothing else is deleted, and the old tip is kept on `<side>-superseded`.
fn restack(o: &Opts, r: &mut Report) -> Result<()> {
    let repo = o.vcs;
    let name = side_name(&r.wip);
    let given = o.resolve.as_deref().unwrap_or("");
    let given = given.strip_prefix("refs/heads/").unwrap_or(given);
    if given != name {
        bail!("refused, nothing changed: --restack works on the one side ref of this wip, {name}");
    }
    let (head, cref) = (format!("refs/heads/{name}"), cake_ref(&name));
    let (Some(tip), Some(s0)) = (rev_opt(repo, &head), rev_opt(repo, &cref)) else {
        bail!("refused, nothing changed: {name} was not written by `cake stand --flatten`");
    };
    let chain = ids(
        repo,
        &Walk::new(but_not(&tip, &[&format!("{s0}^")]))
            .first_parent()
            .order(Order::Oldest),
    )?;
    if chain.first().map(String::as_str) != Some(s0.as_str()) {
        bail!(
            "refused, nothing changed: {name} does not descend from the commit cake wrote: it was amended or replaced"
        );
    }
    let new_c = r
        .rebase
        .flatten
        .as_ref()
        .and_then(|f| f.commit.clone())
        .ok_or_else(|| anyhow!("no conflicted result"))?;
    if new_c == s0 {
        // nothing moved: the side ref already is this merge
        r.side_ref = Some(name);
        r.restacked = Some(Restack {
            carried: vec![],
            undecided: vec![],
        });
        return Ok(());
    }
    // what was decided, and on which blobs
    let msg = message_of(repo, &s0)?;
    let mut old: BTreeMap<String, String> = BTreeMap::new();
    for l in msg.lines() {
        if let Some(v) = l.strip_prefix("Cake-Conflict: ") {
            let p: Vec<&str> = v.splitn(6, ' ').collect();
            if p.len() == 6 {
                old.insert(p[5].to_string(), p[..5].join(" "));
            }
        }
    }
    let mut claims: BTreeMap<String, String> = BTreeMap::new();
    for c in chain.iter().skip(1) {
        for l in message_of(repo, c)?.lines() {
            if let Some(v) = l.strip_prefix("Cake-Resolved: ")
                && let Some((p, w)) = v.rsplit_once(" = ")
            {
                claims.insert(p.to_string(), w.trim().to_string());
            }
        }
    }
    let d = |x: &Option<String>| x.clone().unwrap_or_else(|| "-".into());
    let (mut carried, mut undecided) = (vec![], vec![]);
    let sides: Vec<Side> = r
        .rebase
        .conflicts
        .iter()
        .flat_map(|c| c.sides.clone())
        .collect();
    let mut edits: Vec<TreeEdit> = vec![];
    for s in &sides {
        let key = format!(
            "{} {} {} {} {}",
            s.kind,
            d(&s.base),
            d(&s.wip),
            d(&s.stand),
            d(&s.remote)
        );
        match (old.get(&s.path), claims.get(&s.path)) {
            (Some(k), Some(w)) if *k == key => {
                match (mode_at(repo, &tip, &s.path), entry_at(repo, &tip, &s.path)) {
                    (Some(mode), Some(oid)) => edits.push(TreeEdit::Set {
                        path: s.path.clone(),
                        mode,
                        id: ObjectId::new(oid),
                    }),
                    _ => edits.push(TreeEdit::Remove(s.path.clone())),
                }
                carried.push(format!("{} = {w}", s.path));
            }
            _ => undecided.push(s.path.clone()),
        }
    }
    let replay = if carried.is_empty() {
        new_c.clone()
    } else {
        let t = repo.edit_tree(&new_c, &edits)?;
        let mut m = String::from("decisions carried over a moved stand\n\n");
        for c in &carried {
            m.push_str(&format!("Cake-Resolved: {c}\n"));
        }
        commit_with(repo, &t, &[&new_c], &new_c, &m)?
    };
    // keep the old tip, then move the side ref (compare-and-swap)
    let mut sup = format!("{name}-superseded");
    let mut n = 1;
    while rev_opt(repo, &format!("refs/heads/{sup}")).is_some() {
        n += 1;
        sup = format!("{name}-superseded-{n}");
    }
    set_ref(repo, &format!("refs/heads/{sup}"), &tip, Expect::Any, None)?;
    set_ref(repo, &cref, &new_c, at(&s0), None)?;
    set_ref(repo, &head, &replay, at(&tip), Some("cake stand restack"))?;
    r.side_ref = Some(name);
    r.restacked = Some(Restack { carried, undecided });
    Ok(())
}
