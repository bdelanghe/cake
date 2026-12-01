//! The one place in cake's non-test code that runs the `git` binary.
//!
//! Groups (c) index and working-tree operations, (d) history rewriting and (e) remotes of
//! docs/git-library-port.md are still done by the binary. Each is a typed function here, reached
//! only through [`crate::Vcs`]; `legacy_git` is the single spawn. A later slice replaces a
//! function's body with a library call and nothing outside this file changes.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use crate::model::*;

struct Out {
    ok: bool,
    stdout: Vec<u8>,
    stderr: String,
}

impl Out {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }
}

/// Run `git -C dir args` with `envs` and `stdin`. `prompt`: whether git may ask on a terminal for
/// credentials (network calls may; nothing else does).
fn legacy_git(
    dir: &Path,
    args: &[&str],
    envs: &[(&str, &str)],
    stdin: Option<&[u8]>,
    prompt: bool,
) -> Result<Out> {
    let mut c = Command::new("git");
    c.arg("-C").arg(dir).args(args);
    c.env("GIT_OPTIONAL_LOCKS", "0");
    if !prompt {
        c.env("GIT_TERMINAL_PROMPT", "0");
    }
    for (k, v) in envs {
        c.env(k, v);
    }
    c.stdout(Stdio::piped()).stderr(Stdio::piped());
    c.stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() });
    let mut child = c
        .spawn()
        .map_err(|e| VcsError::Failed(format!("run git: {e}")))?;
    let writer = stdin.map(|b| {
        let mut i = child.stdin.take().expect("piped stdin");
        let b = b.to_vec();
        std::thread::spawn(move || {
            let _ = i.write_all(&b);
        })
    });
    let o = child
        .wait_with_output()
        .map_err(|e| VcsError::Failed(format!("run git: {e}")))?;
    if let Some(w) = writer {
        let _ = w.join();
    }
    Ok(Out {
        ok: o.status.success(),
        stdout: o.stdout,
        stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
    })
}

/// `legacy_git`, failing with the command and what git said when it exits non-zero.
fn must(
    dir: &Path,
    args: &[&str],
    envs: &[(&str, &str)],
    stdin: Option<&[u8]>,
    prompt: bool,
) -> Result<Out> {
    let o = legacy_git(dir, args, envs, stdin, prompt)?;
    if !o.ok {
        return Err(VcsError::Failed(format!("git {}: {}", args.join(" "), o.stderr.trim())));
    }
    Ok(o)
}

fn nul(s: &str) -> Vec<String> {
    s.split('\0').filter(|l| !l.is_empty()).map(String::from).collect()
}

fn index_env(idx: &ScratchIndex) -> String {
    idx.file().to_string_lossy().into_owned()
}

// ---- (a) the one read still run by the binary: a patch that carries binary content

pub(crate) fn patch(repo: &Path, from: &str, to: &str, o: &DiffOptions) -> Result<Patch> {
    let ctx = format!("-U{}", o.context);
    let mut args = vec![
        "diff",
        &ctx,
        "--no-color",
        "--no-ext-diff",
        "--src-prefix=a/",
        "--dst-prefix=b/",
    ];
    if o.binary {
        args.push("--binary");
    }
    if !o.renames {
        args.push("--no-renames");
    }
    args.extend([from, to]);
    must(repo, &args, &[], None, false).map(|o| Patch(o.stdout))
}

pub(crate) fn patch_for(repo: &Path, from: &str, to: &str, paths: &[String]) -> Result<Patch> {
    let mut args = vec![
        "--literal-pathspecs",
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        "--binary",
        "--no-renames",
        from,
        to,
        "--",
    ];
    args.extend(paths.iter().map(String::as_str));
    must(repo, &args, &[], None, false).map(|o| Patch(o.stdout))
}

// ---- (c) the index and working trees

pub(crate) fn index_apply(repo: &Path, idx: &ScratchIndex, patch: &Patch) -> Result<()> {
    let file = index_env(idx);
    must(
        repo,
        &["apply", "--cached", "--unidiff-zero", "--binary", "-"],
        &[("GIT_INDEX_FILE", &file)],
        Some(&patch.0),
        false,
    )
    .map(|_| ())
}

pub(crate) fn index_unapplies(repo: &Path, idx: &ScratchIndex, patch: &Patch) -> bool {
    let file = index_env(idx);
    must(
        repo,
        &["apply", "--cached", "--check", "-R"],
        &[("GIT_INDEX_FILE", &file)],
        Some(&patch.0),
        false,
    )
    .is_ok()
}

pub(crate) fn worktrees(repo: &Path) -> Result<Vec<Worktree>> {
    let o = must(repo, &["worktree", "list", "--porcelain", "-z"], &[], None, false)?;
    let mut out = vec![];
    let mut cur: Option<Worktree> = None;
    for l in o.text().split('\0') {
        if let Some(p) = l.strip_prefix("worktree ") {
            if let Some(w) = cur.take() {
                out.push(w);
            }
            cur = Some(Worktree {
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

pub(crate) fn dirty(path: &Path) -> Result<Vec<StatusEntry>> {
    let o = must(
        path,
        &["status", "--porcelain=v1", "-z", "--untracked-files=normal"],
        &[],
        None,
        false,
    )?;
    let text = o.text();
    let mut it = text.split('\0').filter(|e| !e.is_empty());
    let mut out = vec![];
    while let Some(e) = it.next() {
        let mut cs = e.chars();
        let (Some(x), Some(y), Some(' ')) = (cs.next(), cs.next(), cs.next()) else {
            continue;
        };
        if x != '?' && (x == 'R' || x == 'C') {
            it.next(); // the old path of a rename
        }
        out.push(StatusEntry {
            index: x,
            worktree: y,
            path: cs.as_str().to_string(),
        });
    }
    Ok(out)
}

pub(crate) fn worktree_add(repo: &Path, path: &Path, at: &str) -> Result<()> {
    let p = path.to_string_lossy();
    must(
        repo,
        &["-c", "core.hooksPath=/dev/null", "worktree", "add", "--detach", "--quiet", &p, at],
        &[],
        None,
        false,
    )
    .map(|_| ())
}

pub(crate) fn worktree_remove(repo: &Path, path: &Path) -> Result<()> {
    let p = path.to_string_lossy();
    must(repo, &["worktree", "remove", "--force", &p], &[], None, false).map(|_| ())
}

pub(crate) fn reset_hard(path: &Path, to: &str) -> Result<()> {
    must(path, &["reset", "--hard", "--quiet", to], &[], None, false).map(|_| ())
}

// ---- (d) history rewriting

pub(crate) fn replay(repo: &Path, path: &Path, onto: &str) -> Result<Replay> {
    let ident = legacy_git(repo, &["var", "GIT_COMMITTER_IDENT"], &[], None, false)?.ok;
    let mut envs = vec![("GIT_EDITOR", "true"), ("GIT_SEQUENCE_EDITOR", "true")];
    if !ident {
        envs.push(("GIT_COMMITTER_NAME", "cake stand"));
        envs.push(("GIT_COMMITTER_EMAIL", "cake@localhost"));
    }
    let rb = legacy_git(
        path,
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
            onto,
        ],
        &envs,
        None,
        false,
    )?;
    if rb.ok {
        let head = must(path, &["rev-parse", "HEAD"], &[], None, false)?;
        return Ok(Replay::Done(CommitId::new(head.text().trim())));
    }
    let stopped_at = legacy_git(path, &["rev-parse", "-q", "--verify", "REBASE_HEAD"], &[], None, false)
        .ok()
        .filter(|x| x.ok)
        .map(|x| CommitId::new(x.text().trim()));
    let paths = nul(&legacy_git(path, &["diff", "-z", "--name-only", "--diff-filter=U"], &[], None, false)?.text());
    let _ = legacy_git(path, &["rebase", "--abort"], &[], None, false);
    Ok(Replay::Conflicted {
        stopped_at,
        paths,
        detail: rb.stderr.trim().lines().last().unwrap_or("").to_string(),
    })
}

pub(crate) fn cherry(repo: &Path, upstream: &str, head: &str) -> Result<Vec<(CommitId, bool)>> {
    let o = must(repo, &["cherry", upstream, head], &[], None, false)?;
    Ok(o.text()
        .lines()
        .filter_map(|l| {
            let (mark, id) = l.split_once(' ')?;
            Some((CommitId::new(id.trim()), mark == "-"))
        })
        .collect())
}

pub(crate) fn merge(repo: &Path, ours: &str, theirs: &str) -> Result<Merge> {
    let o = legacy_git(
        repo,
        &["merge-tree", "--write-tree", "-z", "--no-messages", ours, theirs],
        &[],
        None,
        false,
    )?;
    let text = o.text();
    let mut ls = text.split('\0');
    let tree = ls.next().unwrap_or("").trim().to_string();
    if o.ok {
        return Ok(Merge {
            tree: TreeId::new(tree),
            conflicts: vec![],
        });
    }
    if tree.len() < 40 {
        return Err(VcsError::Failed(format!("git merge-tree: {}", o.stderr.trim())));
    }
    let mut conflicts: Vec<MergeConflict> = vec![];
    let mut at: BTreeMap<String, usize> = BTreeMap::new();
    for l in ls.take_while(|l| !l.is_empty()) {
        // `<mode> <oid> <stage>\t<path>`
        let Some((meta, path)) = l.split_once('\t') else { continue };
        let m: Vec<&str> = meta.split(' ').collect();
        if m.len() < 3 {
            continue;
        }
        let i = *at.entry(path.to_string()).or_insert_with(|| {
            conflicts.push(MergeConflict {
                path: path.to_string(),
                ..Default::default()
            });
            conflicts.len() - 1
        });
        let entry = Some(Entry {
            mode: m[0].to_string(),
            id: ObjectId::new(m[1]),
        });
        match m[2] {
            "1" => conflicts[i].base = entry,
            "2" => conflicts[i].ours = entry,
            "3" => conflicts[i].theirs = entry,
            _ => {}
        }
    }
    Ok(Merge {
        tree: TreeId::new(tree),
        conflicts,
    })
}

pub(crate) fn merge_over(repo: &Path, base: &str, ours: &str, theirs: &str) -> Result<Option<TreeId>> {
    let base = format!("--merge-base={base}");
    match must(
        repo,
        &["merge-tree", "--write-tree", "--no-messages", &base, ours, theirs],
        &[],
        None,
        false,
    ) {
        Ok(o) => Ok(Some(TreeId::new(o.text().lines().next().unwrap_or("").trim()))),
        Err(_) => Ok(None),
    }
}

// ---- (e) remotes

pub(crate) fn fetch(repo: &Path, remote: &str, specs: &[RefSpec]) -> Result<()> {
    let specs: Vec<String> = specs
        .iter()
        .map(|s| format!("{}{}:{}", if s.force { "+" } else { "" }, s.src, s.dst))
        .collect();
    let mut args = vec!["fetch", "-q", remote];
    args.extend(specs.iter().map(String::as_str));
    must(repo, &args, &[], None, true).map(|_| ())
}

pub(crate) fn fetch_all(repo: &Path, remote: &str) -> Result<()> {
    must(repo, &["fetch", "--quiet", "--", remote], &[], None, true).map(|_| ())
}

pub(crate) fn fetch_branch(repo: &Path, remote: &str, branch: &str) -> Result<CommitId> {
    must(repo, &["fetch", "-q", remote, branch], &[], None, true)?;
    let head = must(repo, &["rev-parse", "FETCH_HEAD"], &[], None, false)?;
    Ok(CommitId::new(head.text().trim()))
}

pub(crate) fn remote_ref(repo: &Path, remote: &str, name: &str) -> Result<Option<CommitId>> {
    let o = must(repo, &["ls-remote", remote, name], &[], None, true)?;
    Ok(o.text().split_whitespace().next().map(CommitId::new))
}

pub(crate) fn push_leased(repo: &Path, remote: &str, src: &str, dst: &str, lease: &Lease) -> Result<()> {
    let expect = match lease {
        Lease::Absent => String::new(),
        Lease::At(c) => c.to_string(),
    };
    must(
        repo,
        &[
            "push",
            "-q",
            &format!("--force-with-lease={dst}:{expect}"),
            remote,
            &format!("{src}:{dst}"),
        ],
        &[],
        None,
        true,
    )
    .map(|_| ())
}
