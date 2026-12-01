//! Git side: the diff, and the tree property (slices then the fridge rebuild wip's tree exactly).

use std::path::Path;

use anyhow::{Context, Result, bail};
use cake_git::{DiffOptions, LineKind, Patch, ScratchIndex, Vcs};

use crate::cut::Cut;
use crate::diff::{Unit, parse};
use crate::resolve::resolve;

/// The commit id a ref resolves to.
pub fn rev(repo: &dyn Vcs, r: &str) -> Result<String> {
    Ok(repo.resolve_commit(r)?.into())
}

/// Whether `a` is an ancestor of (or is) `b`.
pub fn is_ancestor(repo: &dyn Vcs, a: &str, b: &str) -> bool {
    repo.is_ancestor(a, b)
}

/// The tree `r` names, or `None` when `r` does not resolve (a branch that is not there).
pub fn tree_of(repo: &dyn Vcs, r: &str) -> Option<String> {
    repo.resolve_tree(r).ok().map(String::from)
}

/// After the slice below `head` landed as a squash on `onto`: `head`'s commit again, on `onto`
/// (same message, author, committer and dates). GitHub merges a retargeted PR against the
/// pre-squash merge base, so a slice that edits the lines the one below it edited conflicts though
/// nothing differs; re-parented, it merges as itself. Its tree: `head`'s own when `onto`'s tree is
/// exactly its parent's, else `head`'s change since its parent replayed onto `onto` (a merge with
/// the parent as base: other plans landed in between). `None` when `head` is a merge, already on
/// `onto`, or that replay conflicts (the author's rebase).
pub fn reparent_onto(repo: &dyn Vcs, onto: &str, head: &str) -> Result<Option<String>> {
    let change = repo.change(head)?;
    let [parent] = &change.parents[..] else {
        return Ok(None);
    };
    let onto_id = rev(repo, onto)?;
    if *parent == *onto_id {
        return Ok(None);
    }
    let tree = if tree_of(repo, parent) == tree_of(repo, &onto_id) {
        tree_of(repo, head).context("head has no tree")?
    } else {
        match repo.merge_over(parent, &onto_id, head)? {
            Some(t) => t.into(),
            None => return Ok(None),
        }
    };
    if !conflict_markers(repo, &onto_id, &tree)?.is_empty() {
        return Ok(None);
    }
    // the message exactly as stored, text as it always was
    let new = repo.commit_tree(
        &tree,
        &[onto_id],
        &change.author,
        &change.committer,
        change.message_text().as_bytes(),
    )?;
    Ok(Some(new.into()))
}

/// The conflict-marker lines `to` adds over `from` (both tree-ish), outside Markdown: each as
/// `path: line`. A replay or rebase that kept `<<<<<<<`/`=======`/`>>>>>>>` must never be baked
/// or pushed (home main carried three in tests/tier0-exceptions.txt, 2026-10-29).
pub fn conflict_markers(repo: &dyn Vcs, from: &str, to: &str) -> Result<Vec<String>> {
    let mut hits = vec![];
    for f in repo.file_diffs(from, to, 0, true)? {
        if f.path.ends_with(".md") {
            continue;
        }
        for l in f.hunks.iter().flat_map(|h| &h.lines) {
            if l.kind != LineKind::Added {
                continue;
            }
            let line = String::from_utf8_lossy(&l.text);
            let t = line.strip_suffix('\r').unwrap_or(&line);
            let m = ["<<<<<<<", "=======", ">>>>>>>"].iter().any(|k| {
                t.strip_prefix(k)
                    .is_some_and(|r| r.is_empty() || r.starts_with(' '))
            });
            if m {
                hits.push(format!("{}: {t}", f.path));
            }
        }
    }
    Ok(hits)
}

/// The units of `base..wip`.
pub fn units(repo: &dyn Vcs, base: &str, wip: &str) -> Result<Vec<Unit>> {
    let d = repo.patch(
        base,
        wip,
        &DiffOptions {
            context: 0,
            renames: true,
            binary: true,
        },
    )?;
    Ok(parse(&d.text()))
}

/// Apply units `ix` to the scratch index (which already has `applied`), then count them applied.
fn apply(
    repo: &dyn Vcs,
    idx: &ScratchIndex,
    us: &[Unit],
    ix: &[usize],
    applied: &mut Vec<usize>,
) -> Result<()> {
    repo.index_apply(idx, &Patch(patch_at(us, ix, applied).into_bytes()))?;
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
    repo: &dyn Vcs,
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
pub fn resolved(repo: &dyn Vcs, base: &str, wip: &str, cut: &Cut) -> Result<(Vec<Unit>, Owned)> {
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
    repo: &dyn Vcs,
    base: &str,
    cut: &Cut,
    out: &Path,
    us: &[Unit],
    owned: &Owned,
) -> Result<Vec<(String, String)>> {
    // a scratch index of its own: two writers on one index file collide on its lock
    let idx = repo.scratch_index(base)?;
    let mut prev = repo.scratch_tree(&idx)?.to_string();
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
            apply(repo, &idx, us, ix, &mut applied).with_context(|| format!("apply {o}"))?;
        }
        let tree = repo.scratch_tree(&idx)?.to_string();
        let patch = repo.patch(
            &prev,
            &tree,
            &DiffOptions {
                context: 3,
                renames: false,
                binary: true,
            },
        )?;
        let dir = out.join(o.replace('/', "_"));
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("patch"), patch.text())?;
        std::fs::write(dir.join("tree"), &tree)?;
        prev = tree.clone();
        made.push((o, tree));
    }
    Ok(made)
}

/// The tree of `owners`' hunks alone on `base` (applied in the order given): a slice's own tree is
/// its chain's owners, bottom first. For a plan that is one chain it equals the cumulative step tree.
pub fn tree_of_owners(
    repo: &dyn Vcs,
    base: &str,
    us: &[Unit],
    owned: &Owned,
    owners: &[&str],
) -> Result<String> {
    let idx = repo.scratch_index(base)?;
    let mut applied = Vec::new();
    for o in owners {
        if let Some(ix) = owned.get(*o) {
            apply(repo, &idx, us, ix, &mut applied).with_context(|| format!("apply {o}"))?;
        }
    }
    Ok(repo.scratch_tree(&idx)?.into())
}

/// Apply each slice in order, then the fridge, on a scratch index starting at `base`; the result must be
/// wip's tree. Returns the tree id after each owner, in order.
pub fn tree_check(repo: &dyn Vcs, base: &str, wip: &str, cut: &Cut) -> Result<()> {
    let (us, owned) = resolved(repo, base, wip, cut)?;
    tree_check_with(repo, base, wip, cut, &us, &owned)
}

pub fn tree_check_with(
    repo: &dyn Vcs,
    base: &str,
    wip: &str,
    cut: &Cut,
    us: &[Unit],
    owned: &Owned,
) -> Result<()> {
    let idx = repo.scratch_index(base)?;
    let order: Vec<String> = cut
        .slices
        .iter()
        .map(|s| s.id.clone())
        .chain(["fridge".to_string()])
        .collect();
    let mut applied = Vec::new();
    for o in &order {
        let Some(ix) = owned.get(o) else { continue };
        apply(repo, &idx, us, ix, &mut applied).with_context(|| format!("apply {o}"))?;
    }
    let got = repo.scratch_tree(&idx)?;
    let want = repo.resolve_tree(wip)?;
    if got != want {
        bail!("slices + fridge build tree {got} but wip's tree is {want}");
    }
    Ok(())
}

/// The tree `base` becomes when every owner EXCEPT `skip` is applied: wip without that owner's
/// hunks. Writes nothing but a scratch index; returns the tree id.
pub fn tree_without(
    repo: &dyn Vcs,
    base: &str,
    cut: &Cut,
    us: &[Unit],
    owned: &Owned,
    skip: &str,
) -> Result<String> {
    let idx = repo.scratch_index(base)?;
    let order: Vec<String> = cut
        .slices
        .iter()
        .map(|s| s.id.clone())
        .chain(["fridge".to_string()])
        .collect();
    let mut applied = Vec::new();
    for o in order.iter().filter(|o| *o != skip) {
        let Some(ix) = owned.get(o) else { continue };
        apply(repo, &idx, us, ix, &mut applied).with_context(|| format!("apply {o}"))?;
    }
    Ok(repo.scratch_tree(&idx)?.into())
}
