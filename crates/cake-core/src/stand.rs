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
use std::process::{Command, Stdio};

use anyhow::{Context, Result, anyhow, bail};
use serde::Serialize;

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
}

#[derive(Debug, Clone, Serialize)]
pub struct Applied {
    pub backup: String,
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

struct Wt {
    path: String,
    head: String,
    branch: Option<String>,
    prunable: bool,
}

fn worktrees(repo: &Path) -> Result<Vec<Wt>> {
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
        if name == wip {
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

fn plan_base(o: &Opts, wip: &str) -> Option<String> {
    let text = std::fs::read_to_string(o.repo.join(&o.plan))
        .ok()
        .or_else(|| {
            [
                format!("refs/remotes/{}/{wip}", o.remote),
                format!("refs/heads/{wip}"),
            ]
            .iter()
            .find_map(|r| git(&o.repo, &["show", &format!("{r}:{}", o.plan)]).ok())
        })?;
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

struct Scratch {
    repo: PathBuf,
    dir: tempfile::TempDir,
    path: PathBuf,
}

impl Scratch {
    fn new(repo: &Path, at: &str) -> Result<Scratch> {
        let dir = tempfile::Builder::new().prefix("cake-stand-").tempdir()?;
        let path = dir.path().join("wt");
        let p = path.to_string_lossy().to_string();
        git(
            repo,
            &[
                "-c",
                "core.hooksPath=/dev/null",
                "worktree",
                "add",
                "--detach",
                "--quiet",
                &p,
                at,
            ],
        )?;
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

/// `git merge-tree --write-tree source stand`: the tree, and the conflicted paths if any.
fn merge_tree(repo: &Path, source: &str, stand: &str) -> Result<(String, Vec<String>)> {
    let o = run(
        repo,
        &[
            "merge-tree",
            "--write-tree",
            "-z",
            "--name-only",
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
    let files: Vec<String> = ls.take_while(|l| !l.is_empty()).map(String::from).collect();
    if tree.len() < 40 {
        bail!("git merge-tree: {}", o.err.trim());
    }
    Ok((tree, files))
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
        conflicts: vec![],
        local_content_missing: vec![],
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
    if !mf.is_empty() {
        r.conflicts.push(Conflict {
            kind: "merge".into(),
            commit: None,
            files: mf,
        });
    }
    r.tree_matches = Some(mt == tree);
    r.merge_tree = Some(mt);
    r.predicted_commits = Some(count(repo, &[&format!("{stand}..{target}")])?);
    r.predicted_tree = Some(tree);
    r.predicted_tip = Some(target);
    Ok(r)
}

// ---------------------------------------------------------------- the report

pub fn report(o: &Opts) -> Result<Report> {
    let repo = &o.repo;
    let wip = match &o.wip {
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
            w
        }
        None => {
            let b = run(repo, &["symbolic-ref", "-q", "--short", "HEAD"])?;
            if !b.ok {
                bail!("the checkout is not on a branch: pass --wip");
            }
            b.out.trim().to_string()
        }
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
    let mut rebase = rebase_plan(o, &stand_tip, src, &src_tip, noop)?;
    // when the remote wip replaces the local one, the result must already hold everything the old
    // local tip has: merging that tip into the result changes nothing (patch-ids can be fooled by
    // a later revert on the stand; this cannot)
    if let (true, Some(l), Some(res)) = (src == "remote", &local, &rebase.predicted_tip) {
        rebase.local_content_missing = content_missing(repo, res, l)?;
        // a patch the stand landed and later reverted proves nothing: the content is what counts
        if !rebase.local_content_missing.is_empty() {
            proven = false;
        }
    }

    let mut refusals = vec![];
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
    if src == "remote" && local.is_some() {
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
    for c in &rebase.conflicts {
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
    let clean = proven
        && refusals.is_empty()
        && uncommitted.is_empty()
        && rebase.conflicts.is_empty()
        && rebase.tree_matches != Some(false);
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
    })
}

/// The branch ref a worktree is in the middle of rebasing, if any.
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
    let mut backup = format!("backup/wip-{}", utc(o.now));
    let mut n = 1;
    while rev_opt(repo, &format!("refs/heads/{backup}")).is_some() {
        n += 1;
        backup = format!("backup/wip-{}-{n}", utc(o.now));
    }
    git(repo, &["branch", "--no-track", &backup, &backup_at])?;
    // from here on, any failure names the backup
    let fail = |e: anyhow::Error| anyhow!("{e}; the old tip is kept on {backup}");
    let wts = worktrees(repo)?;
    let holder = wts.iter().find(|w| w.branch.as_deref() == Some(&wip));
    let old = old_local.clone().unwrap_or_else(|| "0".repeat(40));
    let refname = format!("refs/heads/{wip}");
    // compare-and-swap: a commit made since the report is never lost
    git(
        repo,
        &["update-ref", "-m", "cake stand", &refname, &new, &old],
    )
    .map_err(fail)?;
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
            "plan: rebase the {} wip ({}) onto {}",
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
                    "  predicted {} conflict{}: {}",
                    c.kind,
                    c.commit
                        .as_deref()
                        .map(|x| format!(" at {}", short(x)))
                        .unwrap_or_default(),
                    c.files.join(", ")
                );
            }
            if !r.conflicts.is_empty() && r.merges_flattened > 0 {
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
    use super::utc;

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
