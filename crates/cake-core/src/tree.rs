//! Git side: the diff, and the tree property (slices then the fridge rebuild wip's tree exactly).

use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::cut::Cut;
use crate::diff::{Unit, parse};
use crate::resolve::resolve;

pub(crate) fn git(
    repo: &Path,
    args: &[&str],
    envs: &[(&str, &str)],
    stdin: Option<&str>,
) -> Result<String> {
    use std::io::Write;
    use std::process::Stdio;
    let mut c = Command::new("git");
    c.arg("-C")
        .arg(repo)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in envs {
        c.env(k, v);
    }
    if stdin.is_some() {
        c.stdin(Stdio::piped());
    }
    let mut child = c.spawn().context("run git")?;
    if let (Some(s), Some(mut i)) = (stdin, child.stdin.take()) {
        i.write_all(s.as_bytes())?;
    }
    let o = child.wait_with_output()?;
    if !o.status.success() {
        bail!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&o.stderr)
        );
    }
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
}

/// The commit id a ref resolves to.
pub fn rev(repo: &Path, r: &str) -> Result<String> {
    Ok(
        git(repo, &["rev-parse", &format!("{r}^{{commit}}")], &[], None)?
            .trim()
            .to_string(),
    )
}

/// Whether `a` is an ancestor of (or is) `b`.
pub fn is_ancestor(repo: &Path, a: &str, b: &str) -> bool {
    git(repo, &["merge-base", "--is-ancestor", a, b], &[], None).is_ok()
}

/// The tree `r` names, or `None` when `r` does not resolve (a branch that is not there).
pub fn tree_of(repo: &Path, r: &str) -> Option<String> {
    git(
        repo,
        &["rev-parse", "--verify", "-q", &format!("{r}^{{tree}}")],
        &[],
        None,
    )
    .ok()
    .map(|t| t.trim().to_string())
    .filter(|t| !t.is_empty())
}

/// After the slice below `head` landed as a squash on `onto`: `head`'s commit again, on `onto`
/// (same message, author, committer and dates). GitHub merges a retargeted PR against the
/// pre-squash merge base, so a slice that edits the lines the one below it edited conflicts though
/// nothing differs; re-parented, it merges as itself. Its tree: `head`'s own when `onto`'s tree is
/// exactly its parent's, else `head`'s change since its parent replayed onto `onto` (a merge with
/// the parent as base: other plans landed in between). `None` when `head` is a merge, already on
/// `onto`, or that replay conflicts (the author's rebase).
pub fn reparent_onto(repo: &Path, onto: &str, head: &str) -> Result<Option<String>> {
    let parents = git(repo, &["rev-list", "--parents", "-n1", head], &[], None)?;
    let ids: Vec<&str> = parents.split_whitespace().collect();
    let [_, parent] = ids[..] else {
        return Ok(None);
    };
    let onto_id = rev(repo, onto)?;
    if parent == onto_id {
        return Ok(None);
    }
    let tree = if tree_of(repo, parent) == tree_of(repo, &onto_id) {
        tree_of(repo, head).context("head has no tree")?
    } else {
        let base = format!("--merge-base={parent}");
        match git(
            repo,
            &[
                "merge-tree",
                "--write-tree",
                "--no-messages",
                &base,
                &onto_id,
                head,
            ],
            &[],
            None,
        ) {
            Ok(o) => o.lines().next().unwrap_or("").trim().to_string(),
            Err(_) => return Ok(None),
        }
    };
    let field = |f: &str| -> Result<String> {
        Ok(git(
            repo,
            &["log", "-1", &format!("--format={f}"), head],
            &[],
            None,
        )?
        .trim_end_matches('\n')
        .to_string())
    };
    let (an, ae, ad, cn, ce, cd) = (
        field("%an")?,
        field("%ae")?,
        field("%aI")?,
        field("%cn")?,
        field("%ce")?,
        field("%cI")?,
    );
    if !conflict_markers(repo, &onto_id, &tree)?.is_empty() {
        return Ok(None);
    }
    // the message exactly as stored (after the header's blank line)
    let raw = git(repo, &["cat-file", "commit", head], &[], None)?;
    let msg = raw.split_once("\n\n").map_or("", |(_, m)| m).to_string();
    let new = git(
        repo,
        &["commit-tree", &tree, "-p", &onto_id, "-F", "-"],
        &[
            ("GIT_AUTHOR_NAME", &an),
            ("GIT_AUTHOR_EMAIL", &ae),
            ("GIT_AUTHOR_DATE", &ad),
            ("GIT_COMMITTER_NAME", &cn),
            ("GIT_COMMITTER_EMAIL", &ce),
            ("GIT_COMMITTER_DATE", &cd),
        ],
        Some(&msg),
    )?;
    Ok(Some(new.trim().to_string()))
}

/// The conflict-marker lines `to` adds over `from` (both tree-ish), outside Markdown: each as
/// `path: line`. A replay or rebase that kept `<<<<<<<`/`=======`/`>>>>>>>` must never be baked
/// or pushed (home main carried three in tests/tier0-exceptions.txt, 2026-10-29).
pub fn conflict_markers(repo: &Path, from: &str, to: &str) -> Result<Vec<String>> {
    let d = git(
        repo,
        &[
            "diff",
            "-U0",
            "--no-color",
            "--no-ext-diff",
            from,
            to,
            "--",
            ".",
            ":(exclude)*.md",
        ],
        &[],
        None,
    )?;
    let mut path = String::new();
    let mut hits = vec![];
    for l in d.lines() {
        if let Some(p) = l.strip_prefix("+++ b/") {
            path = p.to_string();
        } else if let Some(t) = l.strip_prefix('+')
            && !l.starts_with("+++")
        {
            let m = ["<<<<<<<", "=======", ">>>>>>>"].iter().any(|k| {
                t.strip_prefix(k)
                    .is_some_and(|r| r.is_empty() || r.starts_with(' '))
            });
            if m {
                hits.push(format!("{path}: {t}"));
            }
        }
    }
    Ok(hits)
}

/// The units of `base..wip`. Every diff setting that shapes them is pinned to git's default, so
/// the user's config (diff.noprefix, diff.mnemonicPrefix, diff.algorithm, diff.renames,
/// diff.orderFile, diff.indentHeuristic, diff.interHunkContext, diff.relative) cannot change their
/// paths, ids, hunks or order: a laptop and CI cut the same cake.
pub fn units(repo: &Path, base: &str, wip: &str) -> Result<Vec<Unit>> {
    let d = git(
        repo,
        &[
            "diff",
            "-U0",
            "--no-color",
            "--no-ext-diff",
            "--binary",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "--diff-algorithm=myers",
            "--find-renames",
            "--indent-heuristic",
            "--inter-hunk-context=0",
            "--no-relative",
            "-O/dev/null",
            base,
            wip,
        ],
        &[],
        None,
    )?;
    Ok(parse(&d))
}

/// Apply units `ix` to the scratch index (which already has `applied`), then count them applied.
fn apply(
    repo: &Path,
    env: &[(&str, &str)],
    us: &[Unit],
    ix: &[usize],
    applied: &mut Vec<usize>,
) -> Result<()> {
    git(
        repo,
        &["apply", "--cached", "--unidiff-zero", "--binary", "-"],
        env,
        Some(&patch_at(us, ix, applied)),
    )?;
    applied.extend_from_slice(ix);
    Ok(())
}

/// `@@ -a[,k] +b[,m] @@<rest>` -> (a, k, m, rest).
fn hunk_header(line: &str) -> Option<(i64, i64, i64, &str)> {
    let s = line.strip_prefix("@@ -")?;
    let (ranges, rest) = s.split_once(" @@")?;
    let (old, new) = ranges.split_once(" +")?;
    let range = |r: &str| -> Option<(i64, i64)> {
        match r.split_once(',') {
            Some((a, n)) => Some((a.parse().ok()?, n.parse().ok()?)),
            None => Some((r.parse().ok()?, 1)),
        }
    };
    let (a, k) = range(old)?;
    let (_, m) = range(new)?;
    Some((a, k, m, rest))
}

/// The patch for units `ix` (in diff order) onto a tree that already has units `applied`. The units
/// come from one `base..wip` diff, so their `+` line numbers are wip's; with `-U0` an insert has no
/// context and `git apply` places it by that number. Each header is renumbered for the tree it
/// lands on: the old side shifted by the `applied` hunks above it in the file, the new side also by
/// the hunks above it in this patch.
fn patch_at(us: &[Unit], ix: &[usize], applied: &[usize]) -> String {
    let delta = |j: usize, path: &str, a: i64| -> i64 {
        let u = &us[j];
        match (u.path == path, u.body.lines().next().and_then(hunk_header)) {
            (true, Some((aj, kj, mj, _))) if aj < a => mj - kj,
            _ => 0,
        }
    };
    let mut out = String::new();
    let mut last = "";
    for (n, &i) in ix.iter().enumerate() {
        let u = &us[i];
        if u.header != last {
            out.push_str(&u.header);
            last = &u.header;
        }
        if u.body.is_empty() {
            continue;
        }
        let (first, lines) = u.body.split_once('\n').unwrap_or((&u.body, ""));
        match hunk_header(first) {
            Some((a, k, m, rest)) => {
                let prev: i64 = applied.iter().map(|&j| delta(j, &u.path, a)).sum();
                let here: i64 = ix[..n].iter().map(|&j| delta(j, &u.path, a)).sum();
                let old = a + prev;
                let new = old + here + i64::from(k == 0) - i64::from(m == 0);
                out.push_str(&format!("@@ -{old},{k} +{new},{m} @@{rest}"));
            }
            None => out.push_str(first),
        }
        out.push('\n');
        if !lines.is_empty() {
            out.push_str(lines);
            out.push('\n');
        }
    }
    out
}

/// `cake slice`: apply each slice then the fridge in order onto `base`; for each write
/// `<out>/<id with / as _>/patch` (that step's diff) and return (owner, tree id after it).
pub fn slice(
    repo: &Path,
    base: &str,
    wip: &str,
    cut: &Cut,
    out: &Path,
) -> Result<Vec<(String, String)>> {
    let (us, owned) = resolved(repo, base, wip, cut)?;
    slice_with(repo, base, cut, out, &us, &owned)
}

/// The units of `base..wip` and who owns each; every other function here has a `_with` form that
/// takes this, so a verb resolves once.
pub fn resolved(repo: &Path, base: &str, wip: &str, cut: &Cut) -> Result<(Vec<Unit>, Owned)> {
    let us = units(repo, base, wip)?;
    let owned = resolve(&us, cut).map_err(|p| {
        anyhow::anyhow!(
            p.iter()
                .map(|x| x.to_string())
                .collect::<Vec<_>>()
                .join("\n")
        )
    })?;
    Ok((us, owned))
}

pub type Owned = std::collections::BTreeMap<String, Vec<usize>>;

pub fn slice_with(
    repo: &Path,
    base: &str,
    cut: &Cut,
    out: &Path,
    us: &[Unit],
    owned: &Owned,
) -> Result<Vec<(String, String)>> {
    // a scratch index in its own directory: a temp file removed and re-used as an index could be
    // handed to another process meanwhile, and two gits on one index collide on its .lock
    let idx = tempfile::tempdir()?;
    let idx_path = idx.path().join("index").to_str().unwrap().to_string();
    let env = [("GIT_INDEX_FILE", idx_path.as_str())];
    git(repo, &["read-tree", base], &env, None)?;
    let mut prev = git(repo, &["write-tree"], &env, None)?.trim().to_string();
    let mut made = Vec::new();
    let mut applied = Vec::new();
    let order: Vec<String> = cut
        .slices
        .iter()
        .map(|s| s.id.clone())
        .chain(["fridge".to_string()])
        .collect();
    for o in order {
        if let Some(ix) = owned.get(&o) {
            apply(repo, &env, us, ix, &mut applied).with_context(|| format!("apply {o}"))?;
        }
        let tree = git(repo, &["write-tree"], &env, None)?.trim().to_string();
        let patch = git(
            repo,
            &["diff-tree", "-p", "--binary", &prev, &tree],
            &[],
            None,
        )?;
        let dir = out.join(o.replace('/', "_"));
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("patch"), patch)?;
        std::fs::write(dir.join("tree"), &tree)?;
        prev = tree.clone();
        made.push((o, tree));
    }
    Ok(made)
}

/// The tree of `owners`' hunks alone on `base` (applied in the order given): a slice's own tree is
/// its chain's owners, bottom first. For a plan that is one chain it equals the cumulative step tree.
pub fn tree_of_owners(
    repo: &Path,
    base: &str,
    us: &[Unit],
    owned: &Owned,
    owners: &[&str],
) -> Result<String> {
    // a scratch index in its own directory: a temp file removed and re-used as an index could be
    // handed to another process meanwhile, and two gits on one index collide on its .lock
    let idx = tempfile::tempdir()?;
    let idx_path = idx.path().join("index").to_str().unwrap().to_string();
    let env = [("GIT_INDEX_FILE", idx_path.as_str())];
    git(repo, &["read-tree", base], &env, None)?;
    let mut applied = Vec::new();
    for o in owners {
        if let Some(ix) = owned.get(*o) {
            apply(repo, &env, us, ix, &mut applied).with_context(|| format!("apply {o}"))?;
        }
    }
    Ok(git(repo, &["write-tree"], &env, None)?.trim().to_string())
}

/// Apply each slice in order, then the fridge, on a scratch index starting at `base`; the result must be
/// wip's tree. Returns the tree id after each owner, in order.
pub fn tree_check(repo: &Path, base: &str, wip: &str, cut: &Cut) -> Result<()> {
    let (us, owned) = resolved(repo, base, wip, cut)?;
    tree_check_with(repo, base, wip, cut, &us, &owned)
}

pub fn tree_check_with(
    repo: &Path,
    base: &str,
    wip: &str,
    cut: &Cut,
    us: &[Unit],
    owned: &Owned,
) -> Result<()> {
    // a scratch index in its own directory: a temp file removed and re-used as an index could be
    // handed to another process meanwhile, and two gits on one index collide on its .lock
    let idx = tempfile::tempdir()?;
    let idx_path = idx.path().join("index").to_str().unwrap().to_string();
    let env = [("GIT_INDEX_FILE", idx_path.as_str())];
    git(repo, &["read-tree", base], &env, None)?;
    let order: Vec<String> = cut
        .slices
        .iter()
        .map(|s| s.id.clone())
        .chain(["fridge".to_string()])
        .collect();
    let mut applied = Vec::new();
    for o in &order {
        let Some(ix) = owned.get(o) else { continue };
        apply(repo, &env, us, ix, &mut applied).with_context(|| format!("apply {o}"))?;
    }
    let got = git(repo, &["write-tree"], &env, None)?;
    let want = git(repo, &["rev-parse", &format!("{wip}^{{tree}}")], &[], None)?;
    if got.trim() != want.trim() {
        bail!(
            "slices + fridge build tree {} but wip's tree is {}",
            got.trim(),
            want.trim()
        );
    }
    Ok(())
}

/// The tree `base` becomes when every owner EXCEPT `skip` is applied: wip without that owner's
/// hunks. Writes nothing but a scratch index; returns the tree id.
pub fn tree_without(
    repo: &Path,
    base: &str,
    cut: &Cut,
    us: &[Unit],
    owned: &Owned,
    skip: &str,
) -> Result<String> {
    // a scratch index in its own directory: a temp file removed and re-used as an index could be
    // handed to another process meanwhile, and two gits on one index collide on its .lock
    let idx = tempfile::tempdir()?;
    let idx_path = idx.path().join("index").to_str().unwrap().to_string();
    let env = [("GIT_INDEX_FILE", idx_path.as_str())];
    git(repo, &["read-tree", base], &env, None)?;
    let order: Vec<String> = cut
        .slices
        .iter()
        .map(|s| s.id.clone())
        .chain(["fridge".to_string()])
        .collect();
    let mut applied = Vec::new();
    for o in order.iter().filter(|o| *o != skip) {
        let Some(ix) = owned.get(o) else { continue };
        apply(repo, &env, us, ix, &mut applied).with_context(|| format!("apply {o}"))?;
    }
    Ok(git(repo, &["write-tree"], &env, None)?.trim().to_string())
}
