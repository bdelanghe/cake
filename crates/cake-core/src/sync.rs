//! `cake sync`: after a landing, which slices the trunk now has, and the plan without them.
//! (Ruling 2026-10-29, option (a).)
//! - A slice is landed when the trunk has its content, matched by content, not by order or by PR:
//!   for every path the slice changes (its lock step against the one below it), the trunk's blob
//!   at that path is the one this slice, or a slice above it, left there; or, where the trunk also
//!   changed those files on its own, the slice's patch for them reverses cleanly on the trunk. The lock on disk (the
//!   cake as it was iced before the landing) is the reference, so the match does not depend on
//!   the wip. A slice's root `Cargo.toml` and `Cargo.lock` are what `cake bake` derived for it
//!   ([`crate::cargo`]), so those two also match a derived step tree.
//! - The plan shrinks only once the author has rebased the wip onto the trunk (the trunk is an
//!   ancestor of the wip): before that the wip still carries the landed hunks and the old plan is
//!   the one that ices it. `sync` never rewrites the wip; only `cake stand --apply` does.
//! - Shrinking drops the landed slices, re-points a slice based on a landed one at what that one
//!   stood on, keeps every open PR's branch name (`head` set where the new numbering would rename
//!   it: GitHub closes a PR whose head branch is renamed) and sets `[meta] base` to the trunk. A
//!   remote-tracking trunk (`origin/main`) is a ref git has, not a branch GitHub has, so the plan
//!   then also names the branch PRs go into (`[meta] trunk`), as `cake plan` does.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Result, anyhow, bail};
use serde::Serialize;

use crate::lock::Lock;
use crate::tree::git;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Mark {
    pub slice: String,
    pub landed: bool,
    /// why it is landed, or the first path where the trunk differs
    pub why: String,
}

fn blob(repo: &Path, tree: &str, path: &str) -> Option<String> {
    git(
        repo,
        &["rev-parse", "--verify", "-q", &format!("{tree}:{path}")],
        &[],
        None,
    )
    .ok()
    .map(|s| s.trim().to_string())
}

fn changed(repo: &Path, from: &str, to: &str) -> Result<Vec<String>> {
    let out = git(
        repo,
        &["diff", "--name-only", "-z", "--no-renames", from, to],
        &[],
        None,
    )?;
    Ok(out
        .split('\0')
        .filter(|p| !p.is_empty())
        .map(String::from)
        .collect())
}

/// Which slices of `lock` the tree `onto` has. `derive(tree)`: the tree `cake bake` derives from a
/// step tree (its Cargo workspace), `None` when it derives none; asked only for a root
/// `Cargo.toml` or `Cargo.lock` that matches no step tree as iced.
pub fn marks(
    repo: &Path,
    lock: &Lock,
    onto: &str,
    derive: &mut dyn FnMut(&str) -> Result<Option<String>>,
) -> Result<Vec<Mark>> {
    let onto_tree = crate::tree::tree_of(repo, onto)
        .ok_or_else(|| anyhow!("{onto} does not resolve to a tree"))?;
    let steps: Vec<_> = lock.steps.iter().filter(|s| s.owner != "fridge").collect();
    let mut derived: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut out = vec![];
    for (i, s) in steps.iter().enumerate() {
        let below = match i {
            0 => format!("{}^{{tree}}", lock.base),
            _ => steps[i - 1].tree.clone(),
        };
        // paths whose whole blob is not one this slice (or one above it) left
        let mut rest: Vec<String> = vec![];
        for path in changed(repo, &below, &s.tree)? {
            let have = blob(repo, &onto_tree, &path);
            let above = &steps[i..];
            let mut hit = above.iter().any(|x| blob(repo, &x.tree, &path) == have);
            if !hit && (path == "Cargo.toml" || path == "Cargo.lock") {
                for x in above {
                    if !derived.contains_key(&x.tree) {
                        derived.insert(x.tree.clone(), derive(&x.tree)?);
                    }
                    if let Some(Some(t)) = derived.get(&x.tree)
                        && blob(repo, t, &path) == have
                    {
                        hit = true;
                        break;
                    }
                }
            }
            if !hit {
                rest.push(path);
            }
        }
        // main also changed those files on its own: the slice landed if its hunks are there, i.e.
        // its patch for them reverses cleanly on main
        let landed = rest.is_empty() || reverses(repo, &below, &s.tree, &rest, &onto_tree)?;
        out.push(Mark {
            slice: s.owner.clone(),
            landed,
            why: match (landed, rest.first()) {
                (true, None) => format!("{onto} has its content"),
                (true, Some(_)) => {
                    format!("{onto} has its hunks (and changes of its own around them)")
                }
                (false, p) => format!("{onto} differs at {}", p.map(String::as_str).unwrap_or("?")),
            },
        });
    }
    Ok(out)
}

/// Whether the patch `from`..`to` for `paths` reverse-applies cleanly to the tree `onto`.
fn reverses(repo: &Path, from: &str, to: &str, paths: &[String], onto: &str) -> Result<bool> {
    let mut args = vec!["diff", "--binary", "--no-renames", from, to, "--"];
    args.extend(paths.iter().map(String::as_str));
    let patch = git(repo, &args, &[], None)?;
    let dir = tempfile::tempdir()?;
    let index = dir.path().join("index");
    let env = [("GIT_INDEX_FILE", index.to_str().unwrap())];
    git(repo, &["read-tree", onto], &env, None)?;
    Ok(git(
        repo,
        &["apply", "--cached", "--check", "-R"],
        &env,
        Some(&patch),
    )
    .is_ok())
}

/// Whether the author has rebased `wip` onto `onto` (`onto` is an ancestor of it).
pub fn rebased(repo: &Path, onto: &str, wip: &str) -> bool {
    git(repo, &["merge-base", "--is-ancestor", onto, wip], &[], None).is_ok()
}

/// `plan` without the `landed` slices, on `onto` (its `[meta] base`). `branch`: the branch on
/// GitHub that `onto` stands for when it is a remote-tracking ref (`main` for `origin/main`); it
/// becomes `[meta] trunk` unless the plan names one. `heads`: the branch to keep for a slice whose
/// branch the shrink would otherwise rename. Comments are not kept.
pub fn shrink(
    plan: &str,
    landed: &[String],
    onto: &str,
    branch: Option<&str>,
    heads: &BTreeMap<String, String>,
) -> Result<String> {
    let mut t: toml::Table = toml::from_str(plan)?;
    let meta = t
        .entry("meta")
        .or_insert_with(|| toml::Value::Table(Default::default()))
        .as_table_mut()
        .ok_or_else(|| anyhow!("meta is not a table"))?;
    let mut trunk = meta.get("trunk").and_then(|v| v.as_str()).map(String::from);
    meta.insert("base".into(), toml::Value::String(onto.into()));
    if let (None, Some(b)) = (&trunk, branch) {
        meta.insert("trunk".into(), toml::Value::String(b.into()));
        trunk = Some(b.into());
    }
    // a slice based on the plan's base is now based on the trunk branch
    let new_trunk = trunk.unwrap_or_else(|| onto.to_string());
    let Some(toml::Value::Array(slices)) = t.get_mut("slice") else {
        bail!("the plan has no slices");
    };
    let id = |s: &toml::Value| {
        s.get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    };
    let ids: Vec<String> = slices.iter().map(id).collect();
    // what each slice stands on, as written: Some(slice id) or None (the plan's base)
    let stands: Vec<Option<String>> = slices
        .iter()
        .enumerate()
        .map(|(i, s)| match s.get("base").and_then(|v| v.as_str()) {
            Some(b) if ids.iter().any(|x| x == b) => Some(b.to_string()),
            Some(_) => None,
            None if i > 0 => Some(ids[i - 1].clone()),
            None => None,
        })
        .collect();
    let on = |mut b: Option<String>| -> Option<String> {
        while let Some(x) = b.clone().filter(|x| landed.contains(x)) {
            b = ids
                .iter()
                .position(|y| *y == x)
                .and_then(|j| stands[j].clone());
        }
        b
    };
    let mut kept: Vec<toml::Value> = vec![];
    for (i, mut s) in std::mem::take(slices).into_iter().enumerate() {
        if landed.contains(&ids[i]) {
            continue;
        }
        let prev = kept.last().map(id);
        let tbl = s
            .as_table_mut()
            .ok_or_else(|| anyhow!("slice is not a table"))?;
        match on(stands[i].clone()) {
            b if b == prev && (b.is_some() || prev.is_none()) => {
                tbl.remove("base");
            }
            Some(b) => {
                tbl.insert("base".into(), toml::Value::String(b));
            }
            None => {
                tbl.insert("base".into(), toml::Value::String(new_trunk.clone()));
            }
        }
        if let Some(h) = heads.get(&ids[i]) {
            tbl.insert("head".into(), toml::Value::String(h.clone()));
        }
        kept.push(s);
    }
    if kept.is_empty() {
        bail!("every slice has landed: the cake is eaten (nothing left to plan)");
    }
    *slices = kept;
    Ok(toml::to_string(&t)?)
}
