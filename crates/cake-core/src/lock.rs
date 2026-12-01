//! `cake.lock`: what `cake ice` pins. A cake is iced when its plan resolves (every hunk in exactly
//! one slice or the fridge), the slices then the fridge rebuild wip's tree, and the lock on disk matches.

use cake_git::Vcs;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::cut::Cut;
use crate::resolve::resolve;
use crate::tree;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    pub owner: String,
    pub tree: String,
    /// When this slice was first sliced (unix seconds), carried across re-slicing by [`stamp`].
    /// Never set for the fridge. Not part of whether a lock is stale.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baked: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lock {
    pub plan_sha256: String,
    /// Commit ids the refs resolved to when the cake was iced.
    pub base: String,
    pub wip: String,
    pub final_tree: String,
    pub steps: Vec<Step>,
}

impl Lock {
    pub fn to_toml(&self) -> String {
        toml::to_string(self).expect("lock serializes")
    }
    pub fn parse(text: &str) -> Result<Lock> {
        Ok(toml::from_str(text)?)
    }
}

/// Ice the cake: `Ok(lock)` when iced; `Err(reasons)` (the crumbs and problems) when not.
pub fn ice(
    repo: &dyn Vcs,
    base: &str,
    wip: &str,
    plan_text: &str,
    cut: &Cut,
) -> Result<Lock, Vec<String>> {
    let fail = |e: anyhow::Error| vec![e.to_string()];
    if cut.by_commit() {
        return ice_by_commit(repo, base, wip, plan_text, cut);
    }
    let us = tree::units(repo, base, wip).map_err(fail)?;
    match resolve(&us, cut) {
        Err(p) => Err(p.iter().map(|x| x.to_string()).collect()),
        Ok(owned) => {
            // a slice that needs what only a later owner has does not build: not iced
            let why: Vec<String> = dependencies(repo, base, wip, cut, &us, &owned)
                .map_err(fail)?
                .iter()
                .map(|d| d.to_string())
                .collect();
            if !why.is_empty() {
                return Err(why);
            }
            ice_with(repo, base, wip, plan_text, cut, &us, &owned)
        }
    }
}

/// Ice a plan whose slices are commits: every slice names a commit, the commits are one line of
/// history from the base to the wip in plan order (each the first-parent descendant of the one
/// before, the first of the base), and the last one's tree is the wip's. Each step is its commit's
/// tree; there is no fridge to cut (an empty step closes the lock as for any cake).
fn ice_by_commit(
    repo: &dyn Vcs,
    base: &str,
    wip: &str,
    plan_text: &str,
    cut: &Cut,
) -> Result<Lock, Vec<String>> {
    let fail = |e: anyhow::Error| vec![format!("{e:#}")];
    let id = |r: &str| tree::rev(repo, r).map_err(fail);
    let mut why = vec![];
    let mut steps = vec![];
    let mut below = id(base)?;
    for s in &cut.slices {
        let Some(c) = &s.commit else {
            why.push(format!(
                "{}: a plan of commits needs a commit on every slice",
                s.id
            ));
            continue;
        };
        let c = match tree::rev(repo, c) {
            Ok(c) => c,
            Err(e) => {
                why.push(format!("{}: commit {c}: {e:#}", s.id));
                continue;
            }
        };
        if s.base.is_some() {
            why.push(format!(
                "{}: a slice of commits stands on the commit before it; no `base`",
                s.id
            ));
        }
        if !tree::is_ancestor(repo, &below, &c) || below == c {
            why.push(format!(
                "{}: {} does not come after {} in the wip's history",
                s.id,
                &c[..12],
                &below[..12]
            ));
        }
        let t = tree::tree_of(repo, &c).unwrap_or_default();
        steps.push(Step {
            owner: s.id.clone(),
            tree: t,
            baked: None,
        });
        below = c;
    }
    let w = id(wip)?;
    if below != w && tree::tree_of(repo, &below) != tree::tree_of(repo, &w) {
        why.push(format!(
            "the last slice's commit {} is not the wip {}: every commit must be a slice",
            &below[..12.min(below.len())],
            &w[..12]
        ));
    }
    if !why.is_empty() {
        return Err(why);
    }
    let final_tree = tree::tree_of(repo, &w).unwrap_or_default();
    steps.push(Step {
        owner: "fridge".into(),
        tree: final_tree.clone(),
        baked: None,
    });
    Ok(Lock {
        plan_sha256: format!("{:x}", Sha256::digest(plan_text.as_bytes())),
        base: id(base)?,
        wip: w,
        final_tree,
        steps,
    })
}

/// What each owner needs from a later one ([`crate::deps`]), for a resolved cake.
pub fn dependencies(
    repo: &dyn Vcs,
    base: &str,
    wip: &str,
    cut: &Cut,
    us: &[crate::diff::Unit],
    owned: &tree::Owned,
) -> anyhow::Result<Vec<crate::deps::Dep>> {
    let mut owner_of = vec![String::from("fridge"); us.len()];
    for (o, ix) in owned {
        for &i in ix {
            owner_of[i] = o.clone();
        }
    }
    crate::deps::deps(repo, base, wip, us, &owner_of, &|u, h| cut.sees(u, h))
}

/// `ice` for a caller that already resolved (so a verb diffs and resolves once).
pub fn ice_with(
    repo: &dyn Vcs,
    base: &str,
    wip: &str,
    plan_text: &str,
    cut: &Cut,
    us: &[crate::diff::Unit],
    owned: &tree::Owned,
) -> Result<Lock, Vec<String>> {
    let fail = |e: anyhow::Error| vec![e.to_string()];
    let out = tempfile::tempdir().map_err(|e| fail(e.into()))?;
    let made = tree::slice_with(repo, base, cut, out.path(), us, owned).map_err(fail)?;
    tree::tree_check_with(repo, base, wip, cut, us, owned).map_err(fail)?;
    let id = |r: &str| tree::rev(repo, r).map_err(fail);
    let final_tree = made.last().map(|(_, t)| t.clone()).unwrap_or_default();
    Ok(Lock {
        plan_sha256: format!("{:x}", Sha256::digest(plan_text.as_bytes())),
        base: id(base)?,
        wip: id(wip)?,
        final_tree,
        steps: made
            .into_iter()
            .map(|(owner, tree)| Step {
                owner,
                tree,
                baked: None,
            })
            .collect(),
    })
}

/// Why `on_disk` no longer matches a fresh `now`; empty = still iced.
pub fn stale(on_disk: &Lock, now: &Lock) -> Vec<String> {
    let mut why = Vec::new();
    if on_disk.plan_sha256 != now.plan_sha256 {
        why.push("the plan changed since the lock was written".to_string());
    }
    if on_disk.base != now.base {
        why.push(format!("base moved: {} -> {}", on_disk.base, now.base));
    }
    if on_disk.wip != now.wip {
        why.push(format!("wip moved: {} -> {}", on_disk.wip, now.wip));
    }
    let trees = |l: &Lock| -> Vec<(String, String)> {
        l.steps
            .iter()
            .map(|s| (s.owner.clone(), s.tree.clone()))
            .collect()
    };
    if trees(on_disk) != trees(now) {
        why.push("the step trees differ".to_string());
    }
    why
}

/// Give every slice of `lock` its `baked` time: the one `prev` had for the same slice id (so a
/// slice keeps its age through re-slicing), else `now`. The fridge is never stamped: its clock does
/// not run.
pub fn stamp(lock: &mut Lock, prev: Option<&Lock>, now: u64) {
    for s in &mut lock.steps {
        if s.owner == "fridge" {
            s.baked = None;
            continue;
        }
        s.baked = prev
            .and_then(|p| p.steps.iter().find(|x| x.owner == s.owner))
            .and_then(|x| x.baked)
            .or(Some(now));
    }
}
