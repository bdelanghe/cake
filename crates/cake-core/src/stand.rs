//! `cake stand`: move the wip onto a newer stand (the branch the cake sits on), with proof.
//!
//! cake's other verbs never rewrite the wip (`sync` waits until the author has rebased it). This
//! is the one verb that does the rebase, and it is deliberately separate: `sync` never runs it,
//! and the only caller besides a person is `cake/src/standing.rs` (`cake stand --all`, and
//! `cake watch` for an entry with `stand = true`), which runs a flatten only when it is clean
//! and checked. It only ever moves the local wip branch. Its
//! rules:
//! - A stale local copy is PROVEN stale, never assumed: every commit that is on the local wip but
//!   not on the remote wip is classified by `git patch-id` (patch-equal to a commit on the remote
//!   wip or on the stand), by same subject and same touched paths (similar, not proof), or
//!   unmatched (it exists nowhere remote).
//! - The rebase happens in a temporary detached worktree. The checkout is not touched by a dry
//!   run, and `--apply` moves the branch only after the result is verified.
//! - The wip stays a series of commits (a rebase, not a squash). `cake bake` and `cake ice` read
//!   the wip's tree, so they are unaffected by the new commit ids; the plan is re-iced afterwards
//!   (one the wip keeps in its own tree, by the stand itself: `stand/replan.rs`).
//! - Nothing is pushed and nothing is deleted: the old tip is kept on `backup/wip-<UTC>`. The
//!   push is a separate step, `cake stand --push` (the cake crate's `wip_push.rs`): leased on the
//!   remote commit this kept on a backup, never to a trunk, never where its push policy (`policy/push.toml`) requires a signature.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, anyhow, bail};
use serde::Serialize;

/// `cake stand --merge`: stand a pull request's branch by merging the stand into it, so its
/// commits (and their signatures) are kept as they are.
pub mod merge;
mod quals;
pub mod replan;

pub struct Opts {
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
    /// a local wip tip a flatten does not carry: the caller has proven it is an earlier stand cake made, so the result is made from the remote wip. Any other local tip is carried as always. `--apply` still keeps it on a backup and moves the wip only from it
    pub set_aside: Option<String>,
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
    /// `.qual` files both sides appended to, settled by keeping every record of both
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub kept_both: Vec<String>,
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
    /// when the tree check fails: the paths where the replayed tree and the merge differ
    pub tree_differs: Vec<String>,
    /// files GitHub's merge of the old wip and the stand conflicts on that cake's own merge does
    /// not: GitHub merges with no `.gitattributes` merge driver (`merge=union` and the like)
    pub github_conflicts: Vec<String>,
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
    /// the plan the wip keeps in its own tree, when it keeps one with a lock (see [`replan`])
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<replan::Replanned>,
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

// ---------------------------------------------------------------- git plumbing

struct Out {
    ok: bool,
    raw: Vec<u8>,
    out: String,
    err: String,
}

fn run_env(repo: &Path, args: &[&str], envs: &[(&str, &str)], stdin: Option<&[u8]>) -> Result<Out> {
    let mut c = Command::new("git");
    c.arg("-C").arg(repo).args(args);
    c.env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0");
    for (k, v) in envs {
        c.env(k, v);
    }
    c.stdout(Stdio::piped()).stderr(Stdio::piped());
    c.stdin(if stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    let mut child = c.spawn().context("run git")?;
    let writer = stdin.map(|b| {
        let mut i = child.stdin.take().unwrap();
        let b = b.to_vec();
        std::thread::spawn(move || {
            use std::io::Write;
            let _ = i.write_all(&b);
        })
    });
    let o = child.wait_with_output()?;
    if let Some(w) = writer {
        let _ = w.join();
    }
    Ok(Out {
        ok: o.status.success(),
        raw: o.stdout.clone(),
        out: String::from_utf8_lossy(&o.stdout).into_owned(),
        err: String::from_utf8_lossy(&o.stderr).into_owned(),
    })
}

fn run(repo: &Path, args: &[&str]) -> Result<Out> {
    run_env(repo, args, &[], None)
}

fn git(repo: &Path, args: &[&str]) -> Result<String> {
    let o = run(repo, args)?;
    if !o.ok {
        bail!("git {}: {}", args.join(" "), o.err.trim());
    }
    Ok(o.out)
}

fn rev_opt(repo: &Path, r: &str) -> Option<String> {
    let o = run(
        repo,
        &["rev-parse", "--verify", "-q", &format!("{r}^{{commit}}")],
    )
    .ok()?;
    o.ok.then(|| o.out.trim().to_string())
}

fn is_ancestor(repo: &Path, a: &str, b: &str) -> bool {
    run(repo, &["merge-base", "--is-ancestor", a, b])
        .map(|o| o.ok)
        .unwrap_or(false)
}

/// NUL-separated names (`-z`): no quoting, any byte but NUL in a path.
fn nul(s: &str) -> Vec<String> {
    s.split('\0')
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect()
}

fn lines(s: &str) -> Vec<String> {
    s.lines()
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect()
}

fn count(repo: &Path, args: &[&str]) -> Result<usize> {
    let mut a = vec!["rev-list", "--count"];
    a.extend_from_slice(args);
    Ok(git(repo, &a)?.trim().parse()?)
}

/// `x` against `s`: how many commits `x` has that `s` lacks, and the reverse.
fn pair(repo: &Path, x: &str, s: &str) -> Result<Pair> {
    let o = git(
        repo,
        &["rev-list", "--left-right", "--count", &format!("{x}...{s}")],
    )?;
    let mut it = o.split_whitespace();
    let ahead = it.next().unwrap_or("0").parse()?;
    let behind = it.next().unwrap_or("0").parse()?;
    Ok(Pair { ahead, behind })
}

fn short(s: &str) -> &str {
    &s[..s.len().min(8)]
}

/// `base` then the whitespace-separated revision arguments of `range` (`"A ^B ^C"`).
fn with<'a>(base: &[&'a str], range: &'a str) -> Vec<&'a str> {
    base.iter()
        .copied()
        .chain(range.split_whitespace())
        .collect()
}

/// (commit, patch-id) for every non-merge commit of `range`; `None` when the commit has no patch.
fn patch_ids(repo: &Path, range: &str) -> Result<Vec<(String, Option<String>)>> {
    let commits = lines(&git(repo, &with(&["rev-list", "--no-merges"], range))?);
    let log = run(
        repo,
        &with(
            &[
                "log",
                "-p",
                "--no-merges",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                "--binary",
                "--format=%H",
            ],
            range,
        ),
    )?;
    if !log.ok {
        bail!("git log {range}: {}", log.err.trim());
    }
    let ids = run_env(repo, &["patch-id", "--verbatim"], &[], Some(&log.raw))?;
    let mut by: BTreeMap<String, String> = BTreeMap::new();
    for l in ids.out.lines() {
        if let Some((p, c)) = l.split_once(' ') {
            by.insert(c.trim().to_string(), p.to_string());
        }
    }
    Ok(commits
        .into_iter()
        .map(|c| {
            let p = by.get(&c).cloned();
            (c, p)
        })
        .collect())
}

struct Meta {
    sha: String,
    subject: String,
    paths: Vec<String>,
}

fn metas(repo: &Path, range: &str) -> Result<Vec<Meta>> {
    let o = git(
        repo,
        &with(
            &[
                "-c",
                "core.quotepath=false",
                "log",
                "--no-merges",
                "--name-only",
                "--no-renames",
                "--format=%x01%H%x02%s",
            ],
            range,
        ),
    )?;
    let mut out = vec![];
    for chunk in o.split('\u{1}').filter(|c| !c.trim().is_empty()) {
        let mut ls = chunk.lines();
        let Some((sha, subject)) = ls.next().and_then(|h| h.split_once('\u{2}')) else {
            continue;
        };
        let mut paths: Vec<String> = ls.filter(|l| !l.is_empty()).map(String::from).collect();
        paths.sort();
        out.push(Meta {
            sha: sha.to_string(),
            subject: subject.to_string(),
            paths,
        });
    }
    Ok(out)
}

fn subject_of(repo: &Path, c: &str) -> String {
    git(repo, &["log", "-1", "--format=%s", c])
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

// ---------------------------------------------------------------- the proof

struct Cands {
    on: &'static str,
    range: String,
}

/// Classify every commit of `only` (the local-only range), against the candidate ranges.
fn classify(repo: &Path, only: &str, cands: &[Cands]) -> Result<Vec<Proof>> {
    let all = lines(&git(
        repo,
        &with(&["rev-list", "--reverse", "--topo-order"], only),
    )?);
    let merges: BTreeSet<String> = lines(&git(repo, &with(&["rev-list", "--merges"], only))?)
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

pub(crate) struct Wt {
    pub(crate) path: String,
    head: String,
    pub(crate) branch: Option<String>,
    prunable: bool,
}

/// Every worktree of the repository, with the branch it has checked out.
pub(crate) fn worktrees(repo: &Path) -> Result<Vec<Wt>> {
    let o = git(repo, &["worktree", "list", "--porcelain", "-z"])?;
    let mut out = vec![];
    let mut cur: Option<Wt> = None;
    for l in o.split('\0') {
        if let Some(p) = l.strip_prefix("worktree ") {
            if let Some(w) = cur.take() {
                out.push(w);
            }
            cur = Some(Wt {
                path: p.to_string(),
                head: String::new(),
                branch: None,
                prunable: false,
            });
        } else if let Some(w) = cur.as_mut() {
            if let Some(h) = l.strip_prefix("HEAD ") {
                w.head = h.to_string();
            } else if let Some(b) = l.strip_prefix("branch ") {
                w.branch = Some(b.strip_prefix("refs/heads/").unwrap_or(b).to_string());
            } else if l.starts_with("prunable") {
                w.prunable = true;
            }
        }
    }
    out.extend(cur);
    Ok(out)
}

fn dirty(path: &str) -> Result<Option<Dirty>> {
    let p = Path::new(path);
    let o = git(
        p,
        &["status", "--porcelain=v1", "-z", "--untracked-files=normal"],
    )?;
    let (mut tracked, mut untracked) = (0, 0);
    let mut files = vec![];
    let mut it = o.split('\0').filter(|e| !e.is_empty());
    while let Some(e) = it.next() {
        if e.len() < 3 {
            continue;
        }
        if e.starts_with("??") {
            untracked += 1;
        } else {
            tracked += 1;
            if e.starts_with('R') || e.starts_with('C') {
                it.next(); // the old path of a rename
            }
        }
        files.push(e.to_string());
    }
    Ok((tracked + untracked > 0).then(|| Dirty {
        worktree: path.to_string(),
        tracked,
        untracked,
        files,
    }))
}

fn strays(repo: &Path, wip: &str, wts: &[Wt]) -> Result<Vec<Stray>> {
    let mut out = vec![];
    let refs = git(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname:short) %(objectname)",
            "refs/heads",
        ],
    )?;
    for l in refs.lines() {
        let Some((name, tip)) = l.split_once(' ') else {
            continue;
        };
        if name == wip || name.starts_with("stand/") {
            continue;
        }
        let n = count(repo, &[tip, "--not", "--remotes"])?;
        if n > 0 {
            out.push(Stray {
                kind: "branch".into(),
                name: name.into(),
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
        let n = count(repo, &[&w.head, "--not", "--remotes"])?;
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
        git(&o.repo, &["show", &format!("{r}:{}", o.plan)])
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
            if let Some(t) = rev_opt(&o.repo, &c) {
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
            if let Some(t) = rev_opt(&o.repo, &c) {
                return Ok((c, t));
            }
        }
        bail!("the plan's base {b} does not resolve (try --onto)");
    }
    let head = run(
        &o.repo,
        &[
            "symbolic-ref",
            "-q",
            "--short",
            &format!("refs/remotes/{}/HEAD", o.remote),
        ],
    )?;
    let mut cands = vec![];
    if head.ok {
        cands.push(head.out.trim().to_string());
    }
    cands.push(format!("{}/main", o.remote));
    cands.push(format!("{}/master", o.remote));
    for c in cands {
        if let Some(t) = rev_opt(&o.repo, &c) {
            return Ok((c, t));
        }
    }
    bail!(
        "no default branch for remote {}: fetch it, or pass --onto",
        o.remote
    )
}

// ---------------------------------------------------------------- the rebase, off to the side

/// A worktree in a temporary directory, removed when dropped.
pub(crate) struct Scratch {
    repo: PathBuf,
    dir: tempfile::TempDir,
    pub(crate) path: PathBuf,
}

impl Scratch {
    /// Detached at `at`.
    fn new(repo: &Path, at: &str) -> Result<Scratch> {
        Scratch::add(repo, "cake-stand-", &["--detach"], at)
    }

    /// With `branch` checked out, so a commit there moves it (`cake red`); git refuses a branch
    /// another worktree has checked out.
    pub(crate) fn on(repo: &Path, branch: &str) -> Result<Scratch> {
        Scratch::add(repo, "cake-red-", &[], branch)
    }

    fn add(repo: &Path, prefix: &str, opts: &[&str], at: &str) -> Result<Scratch> {
        let dir = tempfile::Builder::new().prefix(prefix).tempdir()?;
        let path = dir.path().join("wt");
        let p = path.to_string_lossy().to_string();
        let mut args = vec!["-c", "core.hooksPath=/dev/null", "worktree", "add"];
        args.extend_from_slice(opts);
        args.extend(["--quiet", p.as_str(), at]);
        git(repo, &args)?;
        Ok(Scratch {
            repo: repo.to_path_buf(),
            dir,
            path,
        })
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let p = self.path.to_string_lossy().to_string();
        let _ = run(&self.repo, &["worktree", "remove", "--force", &p]);
        let _ = &self.dir;
    }
}

/// `git merge-tree --write-tree source stand`: the tree (with conflict markers where it conflicts),
/// and each conflicted file with the blob on each side.
fn merge_tree_sides(repo: &Path, source: &str, stand: &str) -> Result<(String, Vec<Side>)> {
    let o = run(
        repo,
        &[
            "merge-tree",
            "--write-tree",
            "-z",
            "--no-messages",
            source,
            stand,
        ],
    )?;
    let mut ls = o.out.split('\0');
    let tree = ls.next().unwrap_or("").trim().to_string();
    if o.ok {
        return Ok((tree, vec![]));
    }
    if tree.len() < 40 {
        bail!("git merge-tree: {}", o.err.trim());
    }
    let mut sides: Vec<Side> = vec![];
    let mut modes: BTreeMap<String, [Option<String>; 3]> = BTreeMap::new();
    for l in ls.take_while(|l| !l.is_empty()) {
        // `<mode> <oid> <stage>\t<path>`
        let Some((meta, path)) = l.split_once('\t') else {
            continue;
        };
        let m: Vec<&str> = meta.split(' ').collect();
        if m.len() < 3 {
            continue;
        }
        if !sides.iter().any(|s| s.path == path) {
            sides.push(Side {
                path: path.to_string(),
                ..Default::default()
            });
        }
        let s = sides.iter_mut().find(|s| s.path == path).unwrap();
        let oid = Some(m[1].to_string());
        let md = modes.entry(path.to_string()).or_default();
        match m[2] {
            "1" => {
                s.base = oid;
                md[0] = Some(m[0].into());
            }
            "2" => {
                s.wip = oid;
                md[1] = Some(m[0].into());
                s.wip_mode = Some(m[0].into());
            }
            "3" => {
                s.stand = oid;
                md[2] = Some(m[0].into());
                s.stand_mode = Some(m[0].into());
            }
            _ => {}
        }
    }
    for s in sides.iter_mut() {
        let md = &modes[&s.path];
        let any = |v: &str| md.iter().flatten().any(|m| m == v);
        s.kind = if any("160000") {
            "gitlink"
        } else if any("120000") {
            "symlink"
        } else if s.base.is_some() && (s.wip.is_none() || s.stand.is_none()) {
            "modify/delete"
        } else if [&s.base, &s.wip, &s.stand]
            .iter()
            .filter_map(|x| x.as_deref())
            .any(|oid| is_binary_blob(repo, oid))
        {
            "binary"
        } else if s.base.is_none() {
            "add/add"
        } else {
            "content"
        }
        .into();
    }
    Ok((tree, sides))
}

/// The merge a flatten is made of, checked against and compared with: git's, with the `.qual` files
/// both sides only appended to settled ([`quals`]). Also those files' paths.
fn flat_merge(repo: &Path, ours: &str, theirs: &str) -> Result<(String, Vec<Side>, Vec<String>)> {
    let (tree, sides) = merge_tree_sides(repo, ours, theirs)?;
    quals::settle(repo, tree, sides, ours, theirs)
}

/// The tree a flatten makes of `ours` and `theirs`, or `None` when they conflict. A commit cake
/// made of the two with nobody's decision in it has exactly this tree. Writes objects only.
pub fn clean_tree(repo: &Path, ours: &str, theirs: &str) -> Result<Option<String>> {
    let (tree, sides, _) = flat_merge(repo, ours, theirs)?;
    Ok(sides.is_empty().then_some(tree))
}

fn is_binary_blob(repo: &Path, oid: &str) -> bool {
    run_env(repo, &["cat-file", "blob", oid], &[], None)
        .map(|o| o.raw.iter().take(8000).any(|b| *b == 0))
        .unwrap_or(false)
}

/// Whether `$GIT_DIR/info/attributes` sets a merge attribute. Git reads that file whatever
/// `--attr-source` says, so a merge driver there would hide from [`github_merge_conflicts`] a
/// conflict GitHub sees.
fn info_attributes_set_merge(repo: &Path) -> Result<bool> {
    let p = git(repo, &["rev-parse", "--git-path", "info/attributes"])?;
    let p = Path::new(p.trim());
    let p = if p.is_absolute() { p.to_path_buf() } else { repo.join(p) };
    let Ok(text) = std::fs::read_to_string(&p) else {
        return Ok(false);
    };
    Ok(text.lines().any(|l| {
        let l = l.trim();
        !l.starts_with('#')
            && l.split_whitespace().skip(1).any(|a| {
                let a = a.trim_start_matches(['-', '!']);
                a == "merge" || a.starts_with("merge=")
            })
    }))
}

/// The files GitHub's own merge of `a` and `b` conflicts on. GitHub merges with no merge driver
/// from `.gitattributes` (a `merge=union` there is ignored), so this merges with the attributes
/// read from the empty tree, no attributes file, no system attributes, the text driver as the
/// default and the merge settings at git's defaults. A merge attribute in
/// `$GIT_DIR/info/attributes`, which git always reads, is an error, as is a git too old for
/// `--attr-source` (2.40).
fn github_merge_conflicts(repo: &Path, a: &str, b: &str) -> Result<Vec<String>> {
    Ok(github_merge(repo, a, b)?.1)
}

/// GitHub's merge of `a` and `b` (see `github_merge_conflicts`): the tree git writes, which
/// holds conflict markers in the conflicted files, and those files.
pub fn github_merge(repo: &Path, a: &str, b: &str) -> Result<(String, Vec<String>)> {
    github_merge_clean(repo, a, b).map(|(tree, files, _)| (tree, files))
}

/// [`github_merge`], and whether git calls the merge clean: it can refuse one and name no file (a
/// directory that one side split in two).
pub(crate) fn github_merge_clean(repo: &Path, a: &str, b: &str) -> Result<(String, Vec<String>, bool)> {
    if info_attributes_set_merge(repo)? {
        bail!(
            "$GIT_DIR/info/attributes sets a merge attribute, which git reads whatever the attribute source, so GitHub's view of the merge cannot be checked here: move it to .gitattributes"
        );
    }
    let empty = git(repo, &["hash-object", "-t", "tree", "/dev/null"])?
        .trim()
        .to_string();
    let attr = format!("--attr-source={empty}");
    let o = run_env(
        repo,
        &[
            "-c",
            "core.attributesFile=/dev/null",
            "-c",
            "merge.default=text",
            "-c",
            "merge.renormalize=false",
            "-c",
            "merge.renames=true",
            "-c",
            "merge.directoryRenames=conflict",
            &attr,
            "merge-tree",
            "--write-tree",
            "-z",
            "--name-only",
            "--no-messages",
            a,
            b,
        ],
        &[("GIT_ATTR_NOSYSTEM", "1")],
        None,
    )?;
    let mut ls = o.out.split('\0');
    let tree = ls.next().unwrap_or("").trim().to_string();
    if tree.len() < 40 {
        bail!("git merge-tree with no attributes: {}", o.err.trim());
    }
    let mut files: Vec<String> = vec![];
    if !o.ok {
        for f in ls.take_while(|l| !l.is_empty()) {
            if !files.iter().any(|x| x == f) {
                files.push(f.to_string());
            }
        }
    }
    Ok((tree, files, o.ok))
}

/// [`merge_tree_sides`] with only the conflicted paths.
fn merge_tree(repo: &Path, source: &str, stand: &str) -> Result<(String, Vec<String>)> {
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
    let repo = &o.repo;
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
        tree_differs: vec![],
        github_conflicts: vec![],
        conflicts: vec![],
        local_content_missing: vec![],
        remote_content_missing: vec![],
        flatten: None,
    };
    if noop {
        return Ok(r);
    }
    // which commits of the source the stand already has, by patch-id; the rest replay
    let mine = patch_ids(repo, &format!("{stand}..{source_tip}"))?;
    let theirs: BTreeMap<String, String> = patch_ids(repo, &format!("{source_tip}..{stand}"))?
        .into_iter()
        .filter_map(|(c, p)| p.map(|p| (p, c)))
        .collect();
    let in_order: Vec<String> = lines(&git(
        repo,
        &[
            "rev-list",
            "--reverse",
            "--topo-order",
            &format!("{stand}..{source_tip}"),
        ],
    )?);
    let pid: BTreeMap<String, Option<String>> = mine.into_iter().collect();
    let merges: BTreeSet<String> = lines(&git(
        repo,
        &["rev-list", "--merges", &format!("{stand}..{source_tip}")],
    )?)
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
        let ident = run(repo, &["var", "GIT_COMMITTER_IDENT"])?.ok;
        let envs: Vec<(&str, &str)> = [("GIT_EDITOR", "true"), ("GIT_SEQUENCE_EDITOR", "true")]
            .into_iter()
            .chain(if ident {
                vec![]
            } else {
                vec![
                    ("GIT_COMMITTER_NAME", "cake stand"),
                    ("GIT_COMMITTER_EMAIL", "cake@localhost"),
                ]
            })
            .collect();
        let rb = run_env(
            &sc.path,
            &[
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "rebase.autoSquash=false",
                "-c",
                "rebase.updateRefs=false",
                "rebase",
                "--no-autosquash",
                stand,
            ],
            &envs,
            None,
        )?;
        if !rb.ok {
            let stopped = run(&sc.path, &["rev-parse", "-q", "--verify", "REBASE_HEAD"])
                .ok()
                .filter(|x| x.ok)
                .map(|x| x.out.trim().to_string());
            let files = nul(&run(&sc.path, &["diff", "-z", "--name-only", "--diff-filter=U"])?.out);
            r.conflicts.push(Conflict {
                kind: "rebase".into(),
                commit: stopped,
                files,
                sides: vec![],
            });
            let _ = run(&sc.path, &["rebase", "--abort"]);
            if r.conflicts[0].files.is_empty() {
                r.conflicts[0].files = vec![format!(
                    "(rebase failed: {})",
                    rb.err.trim().lines().last().unwrap_or("")
                )];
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
        target = git(&sc.path, &["rev-parse", "HEAD"])?.trim().to_string();
    }
    let tree = git(repo, &["rev-parse", &format!("{target}^{{tree}}")])?
        .trim()
        .to_string();
    let (mt, mf) = merge_tree(repo, source_tip, stand)?;
    let merge_clean = mf.is_empty();
    if !merge_clean {
        r.conflicts.push(Conflict {
            kind: "merge".into(),
            commit: None,
            files: mf,
            sides: vec![],
        });
    }
    r.tree_matches = Some(mt == tree);
    if mt != tree {
        r.tree_differs = nul(&git(
            repo,
            &["diff", "--name-only", "-z", "--no-renames", &tree, &mt],
        )?);
    }
    // what GitHub says of the branch as it is now (its merge uses no merge driver): information
    // only, as the stood branch contains the stand and GitHub's merge of it is clean
    if merge_clean {
        r.github_conflicts = github_merge_conflicts(repo, source_tip, stand)?;
    }
    r.merge_tree = Some(mt);
    r.predicted_commits = Some(count(repo, &[&format!("{stand}..{target}")])?);
    r.predicted_tree = Some(tree);
    r.predicted_tip = Some(target);
    Ok(r)
}

// ---------------------------------------------------------------- the report

/// Why a replay and a merge can disagree, with the files they disagree on.
fn differs_why(files: &[String]) -> String {
    if files.is_empty() {
        return String::new();
    }
    format!(
        "; they differ in {}. A merge driver in .gitattributes (such as merge=union) can keep in the merge what a later commit of the branch removed, which the replay does not. Nothing was changed: merge the stand into the branch instead of replaying it, or settle those files by hand",
        files.join(", ")
    )
}

/// GitHub's view of the branch as it is now: the files its merge with the stand conflicts on.
fn github_why(files: &[String]) -> String {
    format!(
        "GitHub calls the branch as it is now conflicting in {}: its merge ignores the merge drivers of .gitattributes (such as merge=union) that cake's merge used, and a conflicting pull request runs no pull_request workflow. Standing the branch puts the stand in it, which clears that",
        files.join(", ")
    )
}

// ---------------------------------------------------------------- flatten

fn tree_of(repo: &Path, c: &str) -> Result<String> {
    Ok(git(repo, &["rev-parse", &format!("{c}^{{tree}}")])?
        .trim()
        .to_string())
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
    repo: &Path,
    tree: &str,
    parents: &[&str],
    ident_from: &str,
    msg: &str,
) -> Result<String> {
    let id = git(
        repo,
        &[
            "log",
            "-1",
            "--format=%an%n%ae%n%aI%n%cn%n%ce%n%cI",
            ident_from,
        ],
    )?;
    let v: Vec<&str> = id.lines().collect();
    if v.len() < 6 {
        bail!("cannot read the identity of {ident_from}");
    }
    let envs = [
        ("GIT_AUTHOR_NAME", v[0]),
        ("GIT_AUTHOR_EMAIL", v[1]),
        ("GIT_AUTHOR_DATE", v[2]),
        ("GIT_COMMITTER_NAME", v[3]),
        ("GIT_COMMITTER_EMAIL", v[4]),
        ("GIT_COMMITTER_DATE", v[5]),
    ];
    let mut a = vec!["commit-tree", tree];
    for p in parents {
        a.push("-p");
        a.push(p);
    }
    a.extend(["-F", "-"]);
    let o = run_env(repo, &a, &envs, Some(msg.as_bytes()))?;
    if !o.ok {
        bail!("git commit-tree: {}", o.err.trim());
    }
    Ok(o.out.trim().to_string())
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
    let repo = &o.repo;
    let recorded = |l: &str, r: &str| -> Option<String> {
        let m = rev_opt(repo, &format!("refs/cake/merged/{}", side_name(wip)))?;
        let p = lines(&git(repo, &["rev-list", "--parents", "-n", "1", &m]).ok()?);
        let ps: Vec<&str> = p.first()?.split(' ').skip(1).collect();
        (ps == [l, r]).then_some(m)
    };
    let mut kept_both: Vec<String> = vec![];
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
            let (t, mut sides, kept) = flat_merge(repo, l, r)?;
            kept_both = kept;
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
                    tree_differs: vec![],
                    github_conflicts: vec![],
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
                        kept_both,
                    }),
                });
            }
        }
        (Some(l), None) => ("local", l.into(), None),
        (None, Some(r)) => ("remote", r.into(), None),
        (None, None) => bail!("no wip"),
    };
    let (mt, mut sides, kept) = flat_merge(repo, &src_tip, stand_tip)?;
    sides.sort_by(|a, b| a.path.cmp(&b.path));
    kept_both.extend(kept);
    kept_both.sort();
    kept_both.dedup();
    let folded = count(repo, &[&src_tip, "--not", stand_tip])?;
    let subjects: Vec<String> = lines(&git(
        repo,
        &[
            "log",
            "-n",
            "40",
            "--format=%s",
            &src_tip,
            "--not",
            stand_tip,
        ],
    )?);
    let merges = count(repo, &["--merges", &src_tip, "--not", stand_tip])?;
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
        tree_differs: vec![],
        github_conflicts: vec![],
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
            kept_both,
        }),
    };
    // already flattened: the local wip is the stand plus at most one commit with this very tree
    if let Some(l) = local
        && sides.is_empty()
        && is_ancestor(repo, stand_tip, l)
        && tree_of(repo, l)? == mt
        && count(repo, &[l, "--not", stand_tip])? <= 1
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
fn carried_by(repo: &Path, stand_tip: &str, tip: &str, other: &str) -> bool {
    let Ok(l) = git(repo, &["rev-list", "-n", "20", tip, "--not", stand_tip]) else {
        return false;
    };
    l.lines().any(|c| {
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
fn entry_at(repo: &Path, tree_ish: &str, path: &str) -> Option<String> {
    rev_opt_any(repo, &format!("{tree_ish}:{path}"))
}

fn rev_opt_any(repo: &Path, spec: &str) -> Option<String> {
    let o = run(repo, &["rev-parse", "--verify", "-q", spec]).ok()?;
    o.ok.then(|| o.out.trim().to_string())
}

/// A text file with leftover conflict markers.
fn has_markers(repo: &Path, oid: &str) -> bool {
    let Ok(o) = run_env(repo, &["cat-file", "blob", oid], &[], None) else {
        return false;
    };
    o.raw.split(|b| *b == b'\n').any(|l| {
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
    let repo = &o.repo;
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
    let chain = lines(&git(
        repo,
        &[
            "rev-list",
            "--first-parent",
            "--reverse",
            &tip,
            "--not",
            &format!("{s0}^"),
        ],
    )?);
    if chain.first().map(String::as_str) != Some(s0.as_str()) {
        return Ok((
            vec![format!(
                "{side} does not descend, by first parent, from the commit cake wrote ({}): it was amended or replaced",
                short(&s0)
            )],
            None,
        ));
    }
    let msg = git(repo, &["log", "-1", "--format=%B", &s0])?;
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
        let m = git(repo, &["log", "-1", "--format=%B", c])?;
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
    let changed = nul(&git(
        repo,
        &[
            "diff-tree",
            "-z",
            "-r",
            "--name-only",
            "--no-renames",
            &merge_tree,
            &tip_tree,
        ],
    )?);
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
    let repo = &o.repo;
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
    let repo = &o.repo;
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
    let wip = branch_named(repo, o.wip.as_deref())?;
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
                    &format!("{l} ^{r} ^{stand_tip}"),
                    &[
                        Cands {
                            on: "remote-wip",
                            range: format!("{l}..{r}"),
                        },
                        Cands {
                            on: "stand",
                            range: format!("{l}..{stand_tip}"),
                        },
                    ],
                )?;
            }
            None => {
                proof = classify(
                    repo,
                    &format!("{l} ^{stand_tip}"),
                    &[Cands {
                        on: "stand",
                        range: format!("{l}..{stand_tip}"),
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
    let here = git(repo, &["rev-parse", "--show-toplevel"])
        .map(|s| s.trim().to_string())
        .ok();
    let holder = wts
        .iter()
        .find(|w| w.branch.as_deref() == Some(&wip))
        .map(|w| w.path.clone());
    for p in here.iter().chain(holder.iter()) {
        if seen.insert(std::fs::canonicalize(p).unwrap_or_else(|_| PathBuf::from(p))) {
            uncommitted.extend(dirty(p)?);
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
            Some(r) => run(repo, &["cherry", l, r])?
                .out
                .lines()
                .all(|x| !x.starts_with('+')),
        },
        _ => false,
    };
    let mut resolve_problems = vec![];
    // an earlier stand the caller set aside is not a source
    let carried = local
        .as_deref()
        .filter(|l| o.set_aside.as_deref() != Some(*l));
    let mut rebase = if flat {
        let mut p = flatten_plan(
            o,
            &wip,
            &stand,
            &stand_tip,
            carried,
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
                            carried,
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
        if rebasing_branch(&w.path).as_deref() == Some(&format!("refs/heads/{wip}")) {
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
            "the rebased tree {} is not the three-way merge of the old wip and the stand {}{}",
            rebase.predicted_tree.as_deref().unwrap_or("?"),
            rebase.merge_tree.as_deref().unwrap_or("?"),
            differs_why(&rebase.tree_differs)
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
        repo: repo.display().to_string(),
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
/// The branch `--wip` names (a leading `refs/heads/` dropped), or the one the checkout is on.
/// Refuses anything that is not plainly a branch name: `HEAD`, a leading `-`, a revision.
pub fn branch_named(repo: &Path, wip: Option<&str>) -> Result<String> {
    match wip {
        Some(w) => {
            let w = w.strip_prefix("refs/heads/").unwrap_or(w).to_string();
            let ok = !w.starts_with('-')
                && w != "HEAD"
                && run(repo, &["check-ref-format", "--branch", &w])
                    .map(|c| c.ok && c.out.trim() == w)
                    .unwrap_or(false);
            if !ok {
                bail!("--wip {w}: not a branch name");
            }
            Ok(w)
        }
        None => {
            let b = run(repo, &["symbolic-ref", "-q", "--short", "HEAD"])?;
            if !b.ok {
                bail!("the checkout is not on a branch: pass --wip");
            }
            Ok(b.out.trim().to_string())
        }
    }
}

fn rebasing_branch(worktree: &str) -> Option<String> {
    for d in ["rebase-merge", "rebase-apply"] {
        let o = run(
            Path::new(worktree),
            &["rev-parse", "--git-path", &format!("{d}/head-name")],
        )
        .ok()?;
        let p = PathBuf::from(o.out.trim());
        let p = if p.is_absolute() {
            p
        } else {
            Path::new(worktree).join(p)
        };
        if let Ok(t) = std::fs::read_to_string(p) {
            return Some(t.trim().to_string());
        }
    }
    None
}

/// Paths where `old` has content that `result` lacks: the conflicts, or what changes when `old`
/// is merged into `result`.
fn content_missing(repo: &Path, result: &str, old: &str) -> Result<Vec<String>> {
    let (t, conflicts) = merge_tree(repo, result, old)?;
    if !conflicts.is_empty() {
        return Ok(conflicts);
    }
    let rt = git(repo, &["rev-parse", &format!("{result}^{{tree}}")])?;
    if t == rt.trim() {
        return Ok(vec![]);
    }
    Ok(nul(&git(
        repo,
        &[
            "diff-tree",
            "-z",
            "-r",
            "--name-only",
            "--no-renames",
            rt.trim(),
            &t,
        ],
    )?))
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
    let repo = &o.repo;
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
            git(
                repo,
                &[
                    "update-ref",
                    &format!("refs/cake/merged/{name}"),
                    &r.rebase.source_tip,
                ],
            )?;
        }
        let zero = "0".repeat(40);
        match (&existing, &s0) {
            (Some(_), Some(s)) if *s == c => {}
            (Some(e), Some(s)) if e == s => {
                git(repo, &["update-ref", "-m", "cake stand", &head, &c, e])?;
                git(repo, &["update-ref", &cref, &c, s])?;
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
                git(repo, &["update-ref", &format!("refs/heads/{keep}"), e])?;
                git(repo, &["update-ref", "-m", "cake stand", &head, &c, e])?;
                git(repo, &["update-ref", &cref, &c])?;
            }
            (Some(_), _) => bail!(
                "refused, nothing changed: {name} already holds work made on an older merge: finish it with --resolve {name}, or rename the branch"
            ),
            (None, _) => {
                git(repo, &["update-ref", "-m", "cake stand", &head, &c, &zero])?;
                git(repo, &["update-ref", &cref, &c])?;
            }
        }
        r.side_ref = Some(name);
        return Ok(());
    }
    let mut new = r
        .rebase
        .predicted_tip
        .clone()
        .ok_or_else(|| anyhow!("no predicted result"))?;
    let mut tree = r.rebase.predicted_tree.clone().unwrap_or_default();
    if r.rebase.tree_matches != Some(true) {
        bail!("refused, nothing changed: the result is not verified against the three-way merge");
    }
    // the wip's own plan, iced on that verified result, is one commit more: the wip moves once, to
    // both, and an undo of "the commit the stand made" undoes both
    let mut plan = None;
    if new != r.stand_tip
        && let Some((done, carried)) = replan::carry(o, r, &new)
    {
        if let Some(c) = carried {
            (new, tree) = (c.commit, c.tree);
            r.rebase.predicted_tip = Some(new.clone());
            r.rebase.predicted_tree = Some(tree.clone());
        }
        plan = Some(done);
    }
    let wip = r.wip.clone();
    let old_local = r.local_tip.clone();
    // the old tip is kept
    let backup_at = old_local.clone().or(r.remote_tip.clone()).unwrap();
    // the old tip is kept: reuse a backup that already points at it (a second run, or the other
    // side of a race), else create one, create-only
    let backup_for = |at: &str| -> Option<String> {
        run(
            repo,
            &[
                "for-each-ref",
                "--points-at",
                at,
                "--format=%(refname:short)",
                "refs/heads/backup/",
            ],
        )
        .ok()
        .and_then(|o| {
            o.out
                .lines()
                .filter(|l| l.starts_with("backup/wip-"))
                .map(String::from)
                .next()
        })
    };
    let create = |name: &str, at: &str| -> Result<()> {
        let o = run(
            repo,
            &[
                "update-ref",
                "-m",
                "cake stand backup",
                &format!("refs/heads/{name}"),
                at,
                &"0".repeat(40),
            ],
        )?;
        if o.ok {
            Ok(())
        } else {
            bail!(
                "refused, nothing changed: could not create {name} (another cake stand run is probably moving this wip right now): {}",
                o.err.trim()
            )
        }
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
    let old = old_local.clone().unwrap_or_else(|| "0".repeat(40));
    let refname = format!("refs/heads/{wip}");
    // compare-and-swap: a commit made since the report is never lost
    let mv = run(
        repo,
        &["update-ref", "-m", "cake stand", &refname, &new, &old],
    )?;
    if !mv.ok {
        bail!(
            "refused: {wip} changed since the report (a commit, or another cake stand run); the wip was not moved. The old tip is kept on {backup}; run again"
        );
    }
    let checkout;
    if let Some(h) = holder {
        // only a worktree that already has the wip checked out is reset; the report refused the
        // uncommitted, untracked and ignored paths the result would overwrite
        if let Err(e) = git(Path::new(&h.path), &["reset", "--hard", "--quiet", &new]) {
            let _ = run(repo, &["update-ref", &refname, &old, &new]);
            return Err(fail(e));
        }
        checkout = format!("{} is on {wip} and was reset to the result", h.path);
    } else {
        checkout = format!("no checkout has {wip}: every checkout was left as it was");
    }
    // verify what is on disk
    let now = rev_opt(repo, &refname).unwrap_or_default();
    let now_tree = git(repo, &["rev-parse", &format!("{refname}^{{tree}}")])
        .map_err(fail)?
        .trim()
        .to_string();
    if now != new || now_tree != tree {
        bail!("the wip is {now}, expected {new}: the old tip is kept on {backup}");
    }
    if r.rebase.flatten.is_some() && new != r.stand_tip {
        // recorded by cake itself: "this wip is a flatten of that source"
        let _ = git(
            repo,
            &[
                "update-ref",
                &format!("refs/cake/flat/{new}"),
                &r.rebase.source_tip,
            ],
        );
    }
    let mut not_done = vec![];
    match &r.remote_tip {
        Some(rt) => {
            not_done.push(format!(
                "git push --force-with-lease={wip}:{rt} {} {wip}",
                r.remote
            ));
            not_done.push(format!(
                "cake stand --push --wip {wip} --remote {} --github-repo <owner/name> --apply   (the same push by cake: leased on {rt}, refused if the remote moved or its push policy requires a signature)",
                r.remote
            ));
        }
        None => not_done.push(format!("git push -u {} {wip}", r.remote)),
    }
    if !plan.as_ref().is_some_and(|p| p.iced) {
        not_done.push(format!(
            "cake sync --onto {} --apply   (the plan: drop what landed, re-base on the stand, re-ice)",
            r.stand
        ));
        not_done
            .push("cake ice   (re-ice the cake on the new wip if the plan's base did not move)".into());
    }
    r.applied = Some(Applied {
        backup,
        backup_remote,
        old_tip: backup_at,
        new_tip: new,
        tree,
        checkout,
        plan,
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
                        "  tree check FAILED: result {} vs merge {}{}",
                        r.predicted_tree.as_deref().unwrap_or("?"),
                        r.merge_tree.as_deref().unwrap_or("?"),
                        differs_why(&r.tree_differs)
                    );
                }
                None => {}
            }
            if !r.github_conflicts.is_empty() {
                let _ = writeln!(s, "  {}", github_why(&r.github_conflicts));
            }
            if let Some(f) = r.flatten.as_ref().filter(|f| !f.kept_both.is_empty()) {
                let _ = writeln!(
                    s,
                    "  records: both sides appended to {}; every record of both is kept",
                    f.kept_both.join(", ")
                );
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
            if let Some(p) = &a.plan {
                let _ = match &p.why {
                    None => writeln!(
                        s,
                        "plan: {} is iced on the stood wip and committed with its lock; {} line selector(s) re-anchored",
                        p.plan,
                        p.moved.len()
                    ),
                    Some(why) => writeln!(s, "plan: {} was left as it was: {why}", p.plan),
                };
                for m in &p.moved {
                    let _ = writeln!(s, "  {m}");
                }
            }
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
fn overwrite_clashes(repo: &Path, holder: &str, old: &str, new: &str) -> Result<Vec<String>> {
    let root = Path::new(holder);
    let added = nul(&git(
        repo,
        &[
            "diff",
            "-z",
            "--name-only",
            "--no-renames",
            "--diff-filter=AT",
            old,
            new,
        ],
    )?);
    let tracked = |p: &str| {
        run(repo, &["cat-file", "-e", &format!("{old}:{p}")])
            .map(|o| o.ok)
            .unwrap_or(false)
    };
    let mut out: BTreeSet<String> = BTreeSet::new();
    for p in &added {
        let full = root.join(p);
        // the path itself
        if let Ok(m) = full.symlink_metadata() {
            if m.is_dir() {
                // a directory where the result needs a file: anything in it the old tip does not track
                let under = nul(&git(
                    repo,
                    &["ls-tree", "-r", "-z", "--name-only", old, "--", p],
                )?);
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
fn ref_blocker(repo: &Path, name: &str) -> Option<String> {
    let parts: Vec<&str> = name.split('/').collect();
    (1..parts.len())
        .map(|i| parts[..i].join("/"))
        .find(|p| rev_opt(repo, &format!("refs/heads/{p}")).is_some())
}

/// The mode (`100644`, `120000`, `160000`, ...) a tree holds at `path`, if any.
fn mode_at(repo: &Path, tree_ish: &str, path: &str) -> Option<String> {
    let o = run(repo, &["ls-tree", "-z", tree_ish, "--", path]).ok()?;
    let e = o.out.split('\0').next()?;
    let (meta, p) = e.split_once('\t')?;
    (p == path).then(|| meta.split(' ').next().unwrap_or("").to_string())
}

/// `--resolve <side ref> --restack`: the stand moved under a side ref that holds decisions.
/// Recompute the merge on the new stand (already done in `r`), write it as the new side commit,
/// and replay on top of it the decisions whose base, wip, stand and remote blobs are unchanged;
/// list only the new ones. The old side commit stays reachable from the reflog only if nothing
/// else points at it: nothing else is deleted, and the old tip is kept on `<side>-superseded`.
fn restack(o: &Opts, r: &mut Report) -> Result<()> {
    let repo = &o.repo;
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
    let chain = lines(&git(
        repo,
        &[
            "rev-list",
            "--first-parent",
            "--reverse",
            &tip,
            "--not",
            &format!("{s0}^"),
        ],
    )?);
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
    let msg = git(repo, &["log", "-1", "--format=%B", &s0])?;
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
        for l in git(repo, &["log", "-1", "--format=%B", c])?.lines() {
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
    let dir = tempfile::tempdir()?;
    let idx = dir.path().join("index");
    let idx_s = idx.to_string_lossy().to_string();
    let envs = [("GIT_INDEX_FILE", idx_s.as_str())];
    let ok = |o: Out, what: &str| -> Result<()> {
        if o.ok {
            Ok(())
        } else {
            bail!("{what}: {}", o.err.trim())
        }
    };
    ok(
        run_env(repo, &["read-tree", &new_c], &envs, None)?,
        "read-tree",
    )?;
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
                    (Some(m), Some(oid)) => ok(
                        run_env(
                            repo,
                            &[
                                "update-index",
                                "--add",
                                "--cacheinfo",
                                &format!("{m},{oid},{}", s.path),
                            ],
                            &envs,
                            None,
                        )?,
                        "update-index",
                    )?,
                    _ => ok(
                        run_env(
                            repo,
                            &["update-index", "--force-remove", "--", &s.path],
                            &envs,
                            None,
                        )?,
                        "update-index",
                    )?,
                }
                carried.push(format!("{} = {w}", s.path));
            }
            _ => undecided.push(s.path.clone()),
        }
    }
    let replay = if carried.is_empty() {
        new_c.clone()
    } else {
        let t = run_env(repo, &["write-tree"], &envs, None)?;
        ok(
            Out {
                ok: t.ok,
                raw: vec![],
                out: String::new(),
                err: t.err.clone(),
            },
            "write-tree",
        )?;
        let mut m = String::from("decisions carried over a moved stand\n\n");
        for c in &carried {
            m.push_str(&format!("Cake-Resolved: {c}\n"));
        }
        commit_with(repo, t.out.trim(), &[&new_c], &new_c, &m)?
    };
    // keep the old tip, then move the side ref (compare-and-swap)
    let mut sup = format!("{name}-superseded");
    let mut n = 1;
    while rev_opt(repo, &format!("refs/heads/{sup}")).is_some() {
        n += 1;
        sup = format!("{name}-superseded-{n}");
    }
    git(repo, &["update-ref", &format!("refs/heads/{sup}"), &tip])?;
    git(repo, &["update-ref", &cref, &new_c, &s0])?;
    git(
        repo,
        &[
            "update-ref",
            "-m",
            "cake stand restack",
            &head,
            &replay,
            &tip,
        ],
    )?;
    r.side_ref = Some(name);
    r.restacked = Some(Restack { carried, undecided });
    Ok(())
}
